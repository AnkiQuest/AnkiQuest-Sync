// SPDX-License-Identifier: AGPL-3.0-or-later

//! The checkout a pin is moved in: git and cargo, in one directory.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use crate::history_review::{self, HistoryProposal, Revision};
use crate::source_port::{self, Proposal};
use crate::watched::{Apply, Entry};

/// Whether the push adds to a branch or starts it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Push {
    /// The open pull request's branch: the commit goes on top.
    Update,
    /// No open pull request: a branch left from an old one is deleted first.
    Replace,
    /// A separately prepared source history. Push this exact commit with its index untouched.
    Source(String),
}

pub trait Workspace {
    /// Checks out `branch` of `repo`, replacing the last checkout.
    fn checkout(&self, repo: &str, branch: &str) -> Result<(), String>;
    fn read(&self, path: &str) -> Result<String, String>;
    fn write(&self, path: &str, text: &str) -> Result<(), String>;
    /// Rewrites Cargo.lock for `package`'s new pin.
    fn lock(&self, package: &str) -> Result<(), String>;
    /// Commits every change, if any, and pushes HEAD to `branch`.
    fn push(&self, branch: &str, message: &str, push: Push) -> Result<(), String>;

    fn source_history(
        &self,
        gh: &dyn crate::github::GitHub,
        entry: &Entry,
        revision: &Revision<'_>,
    ) -> Result<HistoryProposal, String>;

    fn source_head(&self, branch: &str) -> Result<Option<String>, String>;
    fn checkout_commit(&self, sha: &str) -> Result<(), String>;
    fn source_port(
        &self,
        gh: &dyn crate::github::GitHub,
        entry: &Entry,
        reviewed: &str,
        tip: &str,
        apply: Apply,
    ) -> Result<Proposal, String>;
}

/// The committer of the job's commits, as in the sync job.
const NAME: &str = "github-actions[bot]";
const EMAIL: &str = "41898282+github-actions[bot]@users.noreply.github.com";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Donor,
    Target,
}

/// All Git operations use a named repository role, including Git's lazy object reads.
pub(crate) struct Git<'a> {
    dir: &'a Path,
    role: Role,
}

impl<'a> Git<'a> {
    pub(crate) fn new(dir: &'a Path, role: Role) -> Self {
        Self { dir, role }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        cmd.current_dir(self.dir).args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "--no-replace-objects",
            "--literal-pathspecs",
        ]);
        if self.role == Role::Donor {
            cmd.args([
                "-c",
                "credential.helper=",
                "-c",
                "credential.https://github.com.helper=",
            ])
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("FALLBACK_TOKEN")
            .env("GIT_TERMINAL_PROMPT", "0");
        }
        cmd.args(args);
        cmd
    }

    pub(crate) fn output(&self, args: &[&str], input: Option<&[u8]>) -> Result<Output, String> {
        Self::run(self.command(args), input)
    }

    pub(crate) fn has_promisor(&self) -> Result<bool, String> {
        let out = self.output(&["config", "--get-regexp", r"^remote\..*\.promisor$"], None)?;
        match out.status.code() {
            Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
                .lines()
                .any(|line| line.split_whitespace().last() == Some("true"))),
            Some(1) => Ok(false),
            _ => Err("could not determine whether the donor lazily fetches blobs".into()),
        }
    }

    fn require_blob_filter(&self) -> Result<(), String> {
        // Check the protocol advertisement before fetching. Git otherwise
        // falls back to a full fetch when a server lacks filter support.
        let mut cmd = self.command(&["-c", "protocol.version=2", "ls-remote", "--heads", "source"]);
        cmd.env("GIT_TRACE_PACKET", "1");
        let out = cmd.output().map_err(|e| e.to_string())?;
        if !out.status.success()
            || !String::from_utf8_lossy(&out.stderr).lines().any(|line| {
                line.split_once("< fetch=")
                    .is_some_and(|(_, features)| features.split_whitespace().any(|f| f == "filter"))
            })
        {
            return Err(
                "donor did not advertise filtered Git fetches; source history was not fetched"
                    .into(),
            );
        }
        Ok(())
    }

    fn run(mut cmd: Command, input: Option<&[u8]>) -> Result<Output, String> {
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
        if input.is_some() {
            cmd.stdin(Stdio::piped());
        }
        let mut child = cmd.spawn().map_err(|e| format!("git: {e}"))?;
        if let Some(input) = input {
            child
                .stdin
                .take()
                .ok_or("git stdin unavailable")?
                .write_all(input)
                .map_err(|e| e.to_string())?;
        }
        child.wait_with_output().map_err(|e| format!("git: {e}"))
    }

    fn stdout(out: Output, command: &str) -> Result<Vec<u8>, String> {
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "git {command}: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    }

    pub(crate) fn bytes(&self, args: &[&str], input: Option<&[u8]>) -> Result<Vec<u8>, String> {
        Self::stdout(
            self.output(args, input)?,
            args.first().copied().unwrap_or_default(),
        )
    }

    pub(crate) fn value(&self, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8(self.bytes(args, None)?)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned())
    }

    /// Find candidate watcher records in protected master history. Anyone can
    /// set this committer name. Only use the matches to skip source already
    /// accepted by master, never to authorize adding new content.
    pub(crate) fn watcher_log(
        &self,
        range: &str,
        trailer: &str,
        format: &str,
    ) -> Result<String, String> {
        self.value(&[
            "log",
            "--no-show-signature",
            "--fixed-strings",
            &format!("--committer={NAME} <{EMAIL}>"),
            &format!("--grep={trailer}"),
            &format!("--format={format}"),
            range,
            "--",
        ])
    }

    pub(crate) fn commit_tree(
        &self,
        tree: &str,
        parents: &[String],
        message: &str,
        author: Option<(&str, &str)>,
        date: &str,
    ) -> Result<String, String> {
        let mut args = vec![
            "-c",
            "i18n.commitEncoding=UTF-8",
            "-c",
            "commit.gpgSign=false",
            "commit-tree",
            tree,
        ];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        args.extend(["-F", "-"]);
        let mut cmd = self.command(&args);
        let (author_name, author_email) = author.unwrap_or((NAME, EMAIL));
        cmd.env("GIT_AUTHOR_NAME", author_name)
            .env("GIT_AUTHOR_EMAIL", author_email)
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_NAME", NAME)
            .env("GIT_COMMITTER_EMAIL", EMAIL)
            .env("GIT_COMMITTER_DATE", date);
        let out = Self::stdout(Self::run(cmd, Some(message.as_bytes()))?, "commit-tree")?;
        Ok(String::from_utf8(out)
            .map_err(|e| e.to_string())?
            .trim()
            .to_owned())
    }
}

/// A shallow clone in `dir`; git reads GH_TOKEN through gh's credential
/// helper (`gh auth setup-git` in the job). A sparse one has only `paths`.
pub struct Checkout {
    dir: PathBuf,
    paths: Vec<String>,
}

impl Checkout {
    pub fn new(dir: PathBuf) -> Checkout {
        Checkout {
            dir,
            paths: Vec::new(),
        }
    }

    /// A blob-less clone with only these files at the root checked out.
    pub fn sparse(dir: PathBuf, paths: &[&str]) -> Checkout {
        let paths = paths.iter().map(|p| format!("/{p}")).collect();
        Checkout { dir, paths }
    }

    fn run(&self, program: &str, args: &[&str]) -> Result<(), String> {
        let out = Command::new(program)
            .current_dir(&self.dir)
            .args(args)
            .output()
            .map_err(|e| format!("{program}: {e}"))?;
        if out.status.success() {
            return Ok(());
        }
        Err(format!(
            "{program} {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }

    fn git(&self, args: &[&str]) -> Result<(), String> {
        Git::new(&self.dir, Role::Target)
            .bytes(args, None)
            .map(|_| ())
    }

    fn fetch_donor(&self, entry: &Entry, reviewed: &str, tip: &str) -> Result<PathBuf, String> {
        source_port::validate(&entry.source, reviewed, tip)?;
        let path = self
            .dir
            .with_extension(format!("{}.donor", entry.source.replace('/', "-")));
        fs::create_dir_all(&path).map_err(|e| e.to_string())?;
        let source = Git::new(&path, Role::Donor);
        source.bytes(&["init", "-q", "--bare"], None)?;
        source.bytes(
            &[
                "config",
                "remote.source.url",
                &format!("https://github.com/{}.git", entry.source),
            ],
            None,
        )?;
        source.bytes(
            &["config", "remote.source.pushurl", "disabled://read-only"],
            None,
        )?;
        source.bytes(&["config", "remote.source.promisor", "true"], None)?;
        source.bytes(
            &["config", "remote.source.partialclonefilter", "blob:none"],
            None,
        )?;
        source.require_blob_filter()?;
        source.bytes(
            &[
                "fetch",
                "-q",
                "--filter=blob:none",
                "--no-recurse-submodules",
                "--no-tags",
                "source",
                reviewed,
                tip,
            ],
            None,
        )?;
        Ok(path)
    }

    /// Whether the work tree differs from HEAD.
    fn changed(&self) -> Result<bool, String> {
        Ok(!Git::new(&self.dir, Role::Target)
            .bytes(&["status", "--porcelain"], None)?
            .is_empty())
    }
}

impl Workspace for Checkout {
    fn source_history(
        &self,
        gh: &dyn crate::github::GitHub,
        entry: &Entry,
        revision: &Revision<'_>,
    ) -> Result<HistoryProposal, String> {
        let target = Git::new(&self.dir, Role::Target);
        if !source_port::revision(revision.base) {
            return Err("invalid protected target revision".into());
        }
        if target.value(&["rev-parse", "--is-shallow-repository"])? == "true" {
            self.git(&[
                "fetch",
                "-q",
                "--no-tags",
                "--no-recurse-submodules",
                "--unshallow",
                "origin",
                revision.base,
            ])?;
        } else {
            self.git(&[
                "fetch",
                "-q",
                "--no-tags",
                "--no-recurse-submodules",
                "origin",
                revision.base,
            ])?;
        }
        self.git(&["checkout", "-q", "--detach", revision.base])?;
        let path = self.fetch_donor(entry, revision.from, revision.tip)?;
        history_review::prepare(
            &Git::new(&path, Role::Donor),
            &target,
            revision,
            &source_port::Filter {
                source: &entry.source,
                apply: Apply::Tree,
                github: Some(gh),
            },
        )
    }

    fn source_head(&self, branch: &str) -> Result<Option<String>, String> {
        let refs = Git::new(&self.dir, Role::Target).value(&[
            "ls-remote",
            "--refs",
            "origin",
            &format!("refs/heads/{branch}"),
        ])?;
        Ok(refs.split_whitespace().next().map(str::to_owned))
    }

    fn checkout_commit(&self, sha: &str) -> Result<(), String> {
        if !source_port::revision(sha) {
            return Err("invalid target parent revision".into());
        }
        self.git(&["fetch", "--no-tags", "--depth=1", "origin", sha])?;
        self.git(&["checkout", "-q", "--detach", sha])
    }

    fn source_port(
        &self,
        gh: &dyn crate::github::GitHub,
        entry: &Entry,
        reviewed: &str,
        tip: &str,
        apply: Apply,
    ) -> Result<Proposal, String> {
        let path = self.fetch_donor(entry, reviewed, tip)?;
        let source = Git::new(&path, Role::Donor);
        source_port::prepare(
            &source,
            &Git::new(&self.dir, Role::Target),
            reviewed,
            tip,
            &source_port::Filter {
                source: &entry.source,
                apply,
                github: Some(gh),
            },
        )
    }

    fn checkout(&self, repo: &str, branch: &str) -> Result<(), String> {
        let _ = fs::remove_dir_all(&self.dir);
        fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let url = format!("https://github.com/{repo}.git");
        let args = ["clone", "-q", "--depth", "1", "--branch", branch, &url, "."];
        if self.paths.is_empty() {
            return self.git(&args);
        }
        let sparse = ["--filter=blob:none", "--sparse"];
        self.git(&[&args[..6], &sparse, &args[6..]].concat())?;
        let mut set = vec!["sparse-checkout", "set", "--no-cone"];
        set.extend(self.paths.iter().map(String::as_str));
        self.git(&set)
    }

    fn read(&self, path: &str) -> Result<String, String> {
        fs::read_to_string(self.dir.join(path)).map_err(|e| format!("{path}: {e}"))
    }

    /// Replaces the file, so a symlink there becomes a file.
    fn write(&self, path: &str, text: &str) -> Result<(), String> {
        let file = self.dir.join(path);
        let _ = fs::remove_file(&file);
        fs::write(file, text).map_err(|e| format!("{path}: {e}"))
    }

    fn lock(&self, package: &str) -> Result<(), String> {
        self.run("cargo", &["update", "-q", "-p", package])
    }

    fn push(&self, branch: &str, message: &str, push: Push) -> Result<(), String> {
        if let Push::Source(sha) = &push {
            if !source_port::revision(sha) {
                return Err("invalid prepared history".into());
            }
            return self.git(&[
                "push",
                "-q",
                "origin",
                &format!("{sha}:refs/heads/{branch}"),
            ]);
        }
        let name = format!("user.name={NAME}");
        let email = format!("user.email={EMAIL}");
        let commit = ["-c", &name, "-c", &email, "commit", "-q", "-m", message];
        if self.changed()? {
            // New files too: a repository may lack the file the job adds
            self.git(&["add", "-A"])?;
            self.git(&commit)?;
        }

        // Like the sync job: a stale branch is deleted, never force-pushed
        if push == Push::Replace {
            let _ = self.git(&["push", "-q", "origin", "--delete", branch]);
        }
        let refspec = format!("HEAD:refs/heads/{branch}");
        self.git(&["push", "-q", "origin", &refspec])
    }
}
