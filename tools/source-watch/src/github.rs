// SPDX-License-Identifier: AGPL-3.0-or-later

//! The GitHub calls the watch job makes, through `gh api`. Blob probes request metadata only.

use std::process::Command;

use serde::Deserialize;

use crate::land::Checks;
use crate::workflow_review::ReviewedPull;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Issue {
    pub number: u64,
    pub title: String,
}

/// An open pull request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Pull {
    pub number: u64,
    pub title: String,
    pub html_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DraftState {
    Open,
    Merged,
    Closed,
}

#[derive(Debug, Clone)]
pub struct DraftPull {
    pub url: String,
    pub head: String,
    pub state: DraftState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub sha: String,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compare {
    pub total: u64,
    pub commits: Vec<Commit>,
}

/// How many of the new commits an issue or pull request lists.
pub const LISTED_COMMITS: usize = 50;
const SHORT_SHA: usize = 10;

impl Compare {
    /// The latest LISTED_COMMITS commits, one `- <sha> <subject>` line each.
    pub fn listing(&self) -> String {
        let skip = self.commits.len().saturating_sub(LISTED_COMMITS);
        let lines: Vec<String> = self.commits[skip..]
            .iter()
            .map(|c| format!("- {} {}", short(&c.sha), c.subject))
            .collect();
        lines.join("\n")
    }
}

/// A commit as titles and lists show it.
pub fn short(sha: &str) -> &str {
    &sha[..sha.len().min(SHORT_SHA)]
}

/// GitHub classifies source blobs without returning their contents.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobMetadata {
    pub oid: String,
    pub byte_size: usize,
    pub is_binary: Option<bool>,
}

pub trait GitHub {
    /// The commit a branch points at.
    fn commit(&self, repo: &str, rev: &str) -> Result<String, String>;
    /// A file's text at a branch.
    fn file(&self, repo: &str, path: &str, rev: &str) -> Result<String, String>;
    fn compare(&self, repo: &str, base: &str, head: &str) -> Result<Compare, String>;
    /// Whether the repository accepts issues.
    fn has_issues(&self, repo: &str) -> Result<bool, String>;
    /// Open issues, without pull requests.
    fn open_issues(&self, repo: &str) -> Result<Vec<Issue>, String>;
    /// Opens an issue and returns its URL.
    fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<String, String>;
    fn edit_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String>;
    /// Comments, then closes as completed.
    fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<(), String>;
    fn default_branch(&self, repo: &str) -> Result<String, String>;
    /// The open pull request from `branch` of the same repository.
    fn open_pull(&self, repo: &str, branch: &str) -> Result<Option<Pull>, String>;
    fn previous_pull(&self, repo: &str, branch: &str) -> Result<Option<DraftPull>, String>;
    fn optional_file(&self, repo: &str, path: &str, rev: &str) -> Result<Option<String>, String>;
    /// Pull requests associated with the last change to this path on the given commit.
    fn file_pulls(&self, repo: &str, rev: &str, path: &str) -> Result<Vec<ReviewedPull>, String>;
    fn blob_metadata(&self, repo: &str, ids: &[&str]) -> Result<Vec<BlobMetadata>, String>;
    fn is_ancestor(&self, repo: &str, older: &str, newer: &str) -> Result<bool, String>;
    /// Opens a pull request and returns its URL.
    fn create_pull(&self, repo: &str, pull: &NewPull) -> Result<String, String>;
    fn edit_pull(&self, repo: &str, number: u64, title: &str, body: &str) -> Result<(), String>;
}

/// What a new pull request says, and where it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewPull {
    pub draft: bool,
    pub base: String,
    pub head: String,
    pub title: String,
    pub body: String,
}

/// `gh api`, with GH_TOKEN from the environment. One repository may use
/// another token: the job's own token writes AnkiQuest-Sync's issues.
pub struct Gh {
    own: Option<(String, String)>,
}

impl Gh {
    pub fn new(own: Option<(String, String)>) -> Gh {
        Gh { own }
    }

    fn find_pull(&self, repo: &str, branch: &str, state: &str) -> Result<Option<Pull>, String> {
        let owner = repo.split('/').next().unwrap_or_default();
        let path = format!("repos/{repo}/pulls?head={owner}:{branch}&state={state}");
        let out = self.api(repo, &[&path, "--jq", ".[0] // empty"])?;
        if out.trim().is_empty() {
            return Ok(None);
        }
        serde_json::from_str(&out).map_err(|e| format!("{path}: {e}"))
    }

    fn api(&self, repo: &str, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new("gh");
        cmd.arg("api").args(args);
        if let Some((own_repo, token)) = &self.own
            && own_repo == repo
        {
            cmd.env("GH_TOKEN", token);
        }

        let out = cmd.output().map_err(|e| format!("gh: {e}"))?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        Err(format!(
            "gh api {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[derive(Deserialize)]
struct RawCompare {
    total_commits: u64,
    commits: Vec<RawCommit>,
}

#[derive(Deserialize)]
struct RawCommit {
    sha: String,
    commit: RawMessage,
}

#[derive(Deserialize)]
struct RawMessage {
    message: String,
}

impl GitHub for Gh {
    fn commit(&self, repo: &str, rev: &str) -> Result<String, String> {
        let path = format!("repos/{repo}/commits/{rev}");
        Ok(self.api(repo, &[&path, "--jq", ".sha"])?.trim().to_owned())
    }

    fn file(&self, repo: &str, path: &str, rev: &str) -> Result<String, String> {
        let url = format!("repos/{repo}/contents/{path}?ref={rev}");
        self.api(
            repo,
            &[&url, "-H", "Accept: application/vnd.github.raw+json"],
        )
    }

    fn compare(&self, repo: &str, base: &str, head: &str) -> Result<Compare, String> {
        let path = format!("repos/{repo}/compare/{base}...{head}");
        let raw: RawCompare =
            serde_json::from_str(&self.api(repo, &[&path])?).map_err(|e| format!("{path}: {e}"))?;
        let commits = raw
            .commits
            .into_iter()
            .map(|c| Commit {
                subject: c
                    .commit
                    .message
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_owned(),
                sha: c.sha,
            })
            .collect();
        Ok(Compare {
            total: raw.total_commits,
            commits,
        })
    }

    fn has_issues(&self, repo: &str) -> Result<bool, String> {
        let path = format!("repos/{repo}");
        match self.api(repo, &[&path, "--jq", ".has_issues"])?.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            other => Err(format!("{path}: has_issues is {other:?}")),
        }
    }

    fn open_issues(&self, repo: &str) -> Result<Vec<Issue>, String> {
        let path = format!("repos/{repo}/issues?state=open&per_page=100");
        let jq = ".[] | select(.pull_request | not) | {number, title}";
        let out = self.api(repo, &["--paginate", &path, "--jq", jq])?;
        out.lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).map_err(|e| format!("{path}: {e}")))
            .collect()
    }

    fn create_issue(&self, repo: &str, title: &str, body: &str) -> Result<String, String> {
        let path = format!("repos/{repo}/issues");
        let (title, body) = (format!("title={title}"), format!("body={body}"));
        let args = [&path, "-f", &title, "-f", &body, "--jq", ".html_url"];
        Ok(self.api(repo, &args)?.trim().to_owned())
    }

    fn edit_issue(&self, repo: &str, number: u64, body: &str) -> Result<(), String> {
        let path = format!("repos/{repo}/issues/{number}");
        let body = format!("body={body}");
        self.api(repo, &["-X", "PATCH", &path, "-f", &body, "--silent"])?;
        Ok(())
    }

    fn close_issue(&self, repo: &str, number: u64, comment: &str) -> Result<(), String> {
        let comments = format!("repos/{repo}/issues/{number}/comments");
        let comment = format!("body={comment}");
        self.api(repo, &[&comments, "-f", &comment, "--silent"])?;

        let path = format!("repos/{repo}/issues/{number}");
        let args = [
            "-X",
            "PATCH",
            &path,
            "-f",
            "state=closed",
            "-f",
            "state_reason=completed",
            "--silent",
        ];
        self.api(repo, &args)?;
        Ok(())
    }

    fn default_branch(&self, repo: &str) -> Result<String, String> {
        let path = format!("repos/{repo}");
        let branch = self.api(repo, &[&path, "--jq", ".default_branch"])?;
        Ok(branch.trim().to_owned())
    }

    fn open_pull(&self, repo: &str, branch: &str) -> Result<Option<Pull>, String> {
        self.find_pull(repo, branch, "open")
    }

    fn previous_pull(&self, repo: &str, branch: &str) -> Result<Option<DraftPull>, String> {
        #[derive(Deserialize)]
        struct Revision {
            sha: String,
        }
        #[derive(Deserialize)]
        struct Prior {
            html_url: String,
            head: Revision,
            state: String,
            merged_at: Option<String>,
        }
        let owner = repo.split('/').next().unwrap_or_default();
        let path = format!(
            "repos/{repo}/pulls?head={owner}:{branch}&state=all&sort=created&direction=desc&per_page=1"
        );
        let response = self.api(repo, &[&path, "--jq", ".[0] // empty"])?;
        if response.trim().is_empty() {
            return Ok(None);
        }
        let prior: Prior = serde_json::from_str(&response).map_err(|e| format!("{path}: {e}"))?;
        let state = match (prior.state.as_str(), prior.merged_at) {
            ("open", None) => DraftState::Open,
            ("closed", Some(_)) => DraftState::Merged,
            ("closed", None) => DraftState::Closed,
            _ => return Err(format!("invalid pull request state for {}", prior.html_url)),
        };
        Ok(Some(DraftPull {
            url: prior.html_url,
            head: prior.head.sha,
            state,
        }))
    }

    fn optional_file(&self, repo: &str, path: &str, rev: &str) -> Result<Option<String>, String> {
        match self.file(repo, path, rev) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.ends_with("(HTTP 404)") => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn file_pulls(&self, repo: &str, rev: &str, path: &str) -> Result<Vec<ReviewedPull>, String> {
        let (owner, name) = repo
            .split_once('/')
            .ok_or("invalid workflow review repository")?;
        let data = self.api(
            repo,
            &[
                "graphql",
                "-f",
                &format!("query={}", include_str!("workflow_reviews.graphql")),
                "-f",
                &format!("owner={owner}"),
                "-f",
                &format!("name={name}"),
                "-f",
                &format!("oid={rev}"),
                "-f",
                &format!("path={path}"),
                "--jq",
                ".data.repository.object.history.nodes[0].associatedPullRequests.nodes // []",
            ],
        )?;
        serde_json::from_str(&data).map_err(|e| format!("invalid workflow review response: {e}"))
    }

    fn blob_metadata(&self, repo: &str, ids: &[&str]) -> Result<Vec<BlobMetadata>, String> {
        const QUERY_BATCH: usize = 64;
        let (owner, name) = repo.split_once('/').ok_or("invalid repository name")?;
        let mut metadata = Vec::new();
        for batch in ids.chunks(QUERY_BATCH) {
            let mut query = String::from(
                "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){",
            );
            for (index, id) in batch.iter().enumerate() {
                if !crate::source_port::revision(id) {
                    return Err("invalid source object ID".into());
                }
                query.push_str(&format!(
                    "b{index}:object(oid:\"{id}\"){{... on Blob{{oid byteSize isBinary}}}} "
                ));
            }
            query.push_str("}}");
            let response = self.api(
                repo,
                &[
                    "graphql",
                    "-f",
                    &format!("query={query}"),
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("name={name}"),
                    "--jq",
                    ".data.repository",
                ],
            )?;
            let mut result: std::collections::BTreeMap<String, Option<BlobMetadata>> =
                serde_json::from_str(&response)
                    .map_err(|e| format!("invalid blob metadata: {e}"))?;
            for (index, id) in batch.iter().enumerate() {
                let info = result
                    .remove(&format!("b{index}"))
                    .flatten()
                    .ok_or("missing source blob metadata")?;
                if info.oid != **id {
                    return Err("source blob metadata does not match the requested ID".into());
                }
                metadata.push(info);
            }
        }
        Ok(metadata)
    }

    fn is_ancestor(&self, repo: &str, older: &str, newer: &str) -> Result<bool, String> {
        let path = format!("repos/{repo}/compare/{older}...{newer}");
        let status = self.api(repo, &[&path, "--jq", ".status"])?;
        match status.trim() {
            "ahead" | "identical" => Ok(true),
            "behind" | "diverged" => Ok(false),
            value => Err(format!("{path}: unexpected comparison status {value:?}")),
        }
    }

    fn create_pull(&self, repo: &str, pull: &NewPull) -> Result<String, String> {
        let path = format!("repos/{repo}/pulls");
        let fields = [
            format!("base={}", pull.base),
            format!("head={}", pull.head),
            format!("title={}", pull.title),
            format!("body={}", pull.body),
        ];
        let mut args = vec![path.as_str()];
        for field in &fields {
            args.extend(["-f", field.as_str()]);
        }
        if pull.draft {
            args.extend(["-F", "draft=true"]);
        }
        args.extend(["--jq", ".html_url"]);
        Ok(self.api(repo, &args)?.trim().to_owned())
    }

    fn edit_pull(&self, repo: &str, number: u64, title: &str, body: &str) -> Result<(), String> {
        let path = format!("repos/{repo}/pulls/{number}");
        let (title, body) = (format!("title={title}"), format!("body={body}"));
        let args = ["-X", "PATCH", &path, "-f", &title, "-f", &body, "--silent"];
        self.api(repo, &args)?;
        Ok(())
    }
}

impl crate::land::Pulls for Gh {
    fn default_branch(&self, repo: &str) -> Result<String, String> {
        GitHub::default_branch(self, repo)
    }

    fn open_pull(&self, repo: &str, branch: &str) -> Result<Option<Pull>, String> {
        GitHub::open_pull(self, repo, branch)
    }

    fn create_pull(&self, repo: &str, pull: &NewPull) -> Result<Pull, String> {
        let url = GitHub::create_pull(self, repo, pull)?;
        let number = url
            .rsplit('/')
            .next()
            .and_then(|n| n.parse().ok())
            .ok_or_else(|| format!("{repo}: no pull request number in {url}"))?;
        Ok(Pull {
            number,
            title: pull.title.clone(),
            html_url: url,
        })
    }

    fn edit_pull(&self, repo: &str, number: u64, title: &str, body: &str) -> Result<(), String> {
        GitHub::edit_pull(self, repo, number, title, body)
    }

    fn close_pull(&self, repo: &str, number: u64, comment: &str) -> Result<(), String> {
        let comments = format!("repos/{repo}/issues/{number}/comments");
        let comment = format!("body={comment}");
        self.api(repo, &[&comments, "-f", &comment, "--silent"])?;

        let path = format!("repos/{repo}/pulls/{number}");
        self.api(
            repo,
            &["-X", "PATCH", &path, "-f", "state=closed", "--silent"],
        )?;
        Ok(())
    }

    /// `gh pr merge --auto`: auto-merge has no REST endpoint. Where the base
    /// branch has a merge queue, the pull request joins it and the queue's
    /// merge method applies.
    fn auto_merge(&self, repo: &str, number: u64) -> Result<(), String> {
        let number = number.to_string();
        let args = ["pr", "merge", &number, "--repo", repo, "--auto", "--squash"];
        gh(&args).map_err(|e| {
            format!(
                "#{number}: auto-merge could not be turned on (allow auto-merge in the \
                 repository's settings): {e}"
            )
        })?;
        Ok(())
    }

    /// The check runs and statuses of the pull request's head, from
    /// `gh pr view --json statusCheckRollup`.
    fn checks(&self, repo: &str, number: u64) -> Result<Checks, String> {
        let number = number.to_string();
        let args = [
            "pr",
            "view",
            &number,
            "--repo",
            repo,
            "--json",
            "statusCheckRollup",
        ];
        let out = gh(&args)?;
        let view: RawChecks = serde_json::from_str(&out).map_err(|e| format!("#{number}: {e}"))?;
        Ok(rollup(&view.status_check_rollup))
    }

    /// `gh pr merge --admin`: merges past the approval rule and the merge
    /// queue, which the account's pull request bypass allows.
    fn bypass_merge(&self, repo: &str, number: u64) -> Result<(), String> {
        let number = number.to_string();
        gh(&[
            "pr", "merge", &number, "--repo", repo, "--admin", "--squash",
        ])?;
        Ok(())
    }
}

/// Runs `gh` with `args` and returns its output.
fn gh(args: &[&str]) -> Result<String, String> {
    let out = Command::new("gh")
        .args(args)
        .output()
        .map_err(|e| format!("gh: {e}"))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(format!(
        "gh {}: {}",
        args.first().copied().unwrap_or_default(),
        String::from_utf8_lossy(&out.stderr).trim()
    ))
}

#[derive(Deserialize)]
struct RawChecks {
    #[serde(rename = "statusCheckRollup")]
    status_check_rollup: Vec<RawCheck>,
}

/// A check run (`status`, `conclusion`) or a commit status (`state`).
#[derive(Deserialize, Default)]
#[serde(default)]
struct RawCheck {
    status: Option<String>,
    conclusion: Option<String>,
    state: Option<String>,
}

/// Conclusions and states that let a pull request merge.
const PASSING: [&str; 3] = ["SUCCESS", "SKIPPED", "NEUTRAL"];
/// Check run statuses of a check that has not finished.
const RUNNING: [&str; 4] = ["QUEUED", "IN_PROGRESS", "WAITING", "PENDING"];
/// A commit status that has not finished.
const STATUS_PENDING: &str = "PENDING";

/// Pending while any check runs or none reported; failed on any other result.
fn rollup(checks: &[RawCheck]) -> Checks {
    if checks.is_empty() {
        return Checks::Pending;
    }
    let mut result = Checks::Passed;
    for check in checks {
        let running = check
            .status
            .as_deref()
            .is_some_and(|s| RUNNING.contains(&s))
            || check.state.as_deref() == Some(STATUS_PENDING);
        if running {
            result = Checks::Pending;
            continue;
        }
        let verdict = check.conclusion.as_deref().or(check.state.as_deref());
        if !verdict.is_some_and(|v| PASSING.contains(&v)) {
            return Checks::Failed;
        }
    }
    result
}

#[cfg(test)]
mod rollup_tests {
    use super::*;

    fn run(status: &str, conclusion: Option<&str>) -> RawCheck {
        RawCheck {
            status: Some(status.into()),
            conclusion: conclusion.map(Into::into),
            state: None,
        }
    }

    fn status(state: &str) -> RawCheck {
        RawCheck {
            state: Some(state.into()),
            ..RawCheck::default()
        }
    }

    #[test]
    fn passes_when_every_check_succeeded_or_was_skipped() {
        let checks = [
            run("COMPLETED", Some("SUCCESS")),
            run("COMPLETED", Some("SKIPPED")),
            status("SUCCESS"),
        ];
        assert_eq!(rollup(&checks), Checks::Passed);
    }

    #[test]
    fn waits_while_a_check_runs_or_none_reported() {
        assert_eq!(rollup(&[]), Checks::Pending);
        let checks = [run("COMPLETED", Some("SUCCESS")), run("IN_PROGRESS", None)];
        assert_eq!(rollup(&checks), Checks::Pending);
        assert_eq!(rollup(&[status("PENDING")]), Checks::Pending);
    }

    #[test]
    fn fails_on_any_failed_or_cancelled_check() {
        let checks = [run("IN_PROGRESS", None), run("COMPLETED", Some("FAILURE"))];
        assert_eq!(rollup(&checks), Checks::Failed);
        assert_eq!(
            rollup(&[run("COMPLETED", Some("CANCELLED"))]),
            Checks::Failed
        );
        assert_eq!(rollup(&[status("ERROR")]), Checks::Failed);
    }
}
