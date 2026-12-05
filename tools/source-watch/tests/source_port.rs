// SPDX-License-Identifier: AGPL-3.0-or-later

//! Run the real preview command against completely separate, local Git stores.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Fixture {
    root: PathBuf,
    donor: PathBuf,
    target: PathBuf,
    from: String,
}

fn git(path: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .current_dir(path)
        .args(["-c", "user.name=test", "-c", "user.email=test@localhost"])
        .args(args)
        .output()
        .unwrap()
}

/// The ID the workflow hold records for `rev`: a tree of its `.github` and
/// `.gitmodules` entries, as `git ls-tree <rev> -- .github .gitmodules | git mktree` gives.
fn held(repo: &Path, rev: &str) -> String {
    use std::io::Write;
    use std::process::Stdio;
    let entries = git(
        repo,
        &["ls-tree", "-z", rev, "--", ".github", ".gitmodules"],
    )
    .stdout;
    let mut mktree = Command::new("git")
        .current_dir(repo)
        .args(["mktree", "-z"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    mktree.stdin.take().unwrap().write_all(&entries).unwrap();
    success(mktree.wait_with_output().unwrap())
}

fn success(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

fn put(tree: &Path, path: &str, data: impl AsRef<[u8]>) {
    let dest = tree.join(path);
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(dest, data).unwrap();
}

fn commit(tree: &Path, subject: &str) -> String {
    success(git(tree, &["add", "-A"]));
    success(git(tree, &["commit", "--allow-empty", "-qm", subject]));
    success(git(tree, &["rev-parse", "HEAD"]))
}

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("source-port-{}-{name}", std::process::id()));
        let donor = root.join("donor");
        let target = root.join("target");
        for dir in [&donor, &target] {
            fs::create_dir_all(dir).unwrap();
            success(git(dir, &["init", "-q", "-b", "master"]));
        }
        put(&donor, "rslib/src/scheduler/conflict.rs", "old value\n");
        let from = commit(&donor, "source before update");
        put(
            &target,
            "rslib/src/scheduler/conflict.rs",
            "local implementation\n",
        );
        commit(&target, "trusted target history");
        Self {
            root,
            donor,
            target,
            from,
        }
    }

    fn preview(&self, from: &str, tip: &str, library: bool) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_source-watch"));
        command
            .arg("preview")
            .arg(&self.donor)
            .arg(&self.target)
            .args([from, tip, "owner/source"]);
        if library {
            command.arg("--patches-only");
        }
        command.output().unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    /// Begin the donor's history at a commit already trusted by the target.
    fn shared_history(name: &str) -> (Self, String) {
        let fixture = Self::new(name);
        let common = success(git(&fixture.target, &["rev-parse", "HEAD"]));
        success(git(
            &fixture.donor,
            &["fetch", "--quiet", fixture.target.to_str().unwrap(), "HEAD"],
        ));
        success(git(
            &fixture.donor,
            &["switch", "--quiet", "-c", "upstream", "FETCH_HEAD"],
        ));
        (fixture, common)
    }

    fn preview_history(&self, from: &str, tip: &str, previous_filtered: Option<&str>) -> Output {
        self.source_history("owner/source", from, tip, previous_filtered)
    }

    fn source_history(
        &self,
        source: &str,
        from: &str,
        tip: &str,
        previous_filtered: Option<&str>,
    ) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_source-watch"));
        command
            .arg("preview-history")
            .arg(&self.donor)
            .arg(&self.target)
            .args([from, tip, source]);
        command.args(previous_filtered);
        command.output().unwrap()
    }

    fn checkpoint(&self, head: &str) -> serde_json::Value {
        let data = success(git(
            &self.target,
            &[
                "show",
                &format!("{head}:.ankiquest/source-ports/history/owner/source.json"),
            ],
        ));
        serde_json::from_str(&data).unwrap()
    }
}

fn proposed_head(report: &str) -> &str {
    report
        .lines()
        .find_map(|line| line.strip_prefix("Proposed head: "))
        .expect("preview identifies its commit")
}

#[test]
fn history_preview_keeps_both_parents_full_allowed_trees_and_a_repeatable_checkpoint() {
    let (f, common) = Fixture::shared_history("history-clean");
    put(&f.target, "target-notes.md", "target only\n");
    let base = commit(&f.target, "protected target work");
    let index = success(git(&f.target, &["write-tree"]));
    put(
        &f.donor,
        "docs/release-notes.md",
        "allowed historical documentation\n",
    );
    put(
        &f.donor,
        "rslib/src/scheduler/count.rs",
        "pub const COUNT: usize = 2;\n",
    );
    let donated = commit(&f.donor, "source change");

    // The first complete import is needed even when its old range cursor is current.
    let report = success(f.preview_history(&donated, &donated, None));
    assert!(
        report.contains("merged the filtered source with the default branch cleanly"),
        "{report}"
    );
    assert!(!report.contains("Proposed workflows"));
    let head = proposed_head(&report);
    let ck = f.checkpoint(head);
    let filtered = ck["filtered"].as_str().unwrap();
    assert_eq!(ck["from"], donated);
    assert_eq!(ck["to"], donated);
    assert_eq!(ck["previous_filtered"], filtered);
    assert_eq!(ck["base"], base);
    assert_eq!(
        success(git(&f.target, &["show", "-s", "--format=%P", head])),
        format!("{base} {filtered}")
    );
    assert_eq!(
        success(git(
            &f.target,
            &["show", &format!("{head}:target-notes.md")]
        )),
        "target only"
    );
    assert_eq!(
        success(git(
            &f.target,
            &["show", &format!("{head}:docs/release-notes.md")]
        )),
        "allowed historical documentation"
    );
    assert!(
        !git(&f.target, &["cat-file", "-e", &donated])
            .status
            .success()
    );
    assert_eq!(report, success(f.preview_history(&donated, &donated, None)));
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), base);
    assert_eq!(success(git(&f.target, &["write-tree"])), index);
    assert!(success(git(&f.target, &["status", "--porcelain"])).is_empty());

    success(git(&f.target, &["merge", "--ff-only", "--quiet", head]));
    put(&f.donor, "docs/next.md", "the next allowed change\n");
    let next = commit(&f.donor, "next source change");
    let report = success(f.preview_history(&donated, &next, Some(filtered)));
    let next_head = proposed_head(&report);
    let next_ck = f.checkpoint(next_head);
    assert_eq!(next_ck["previous_filtered"], filtered);
    assert_eq!(next_ck["base"], head);
    assert_eq!(next_ck["from"], donated);
    assert_eq!(next_ck["to"], next);
    success(git(
        &f.target,
        &["merge-base", "--is-ancestor", filtered, next_head],
    ));
    assert!(!git(&f.target, &["cat-file", "-e", &next]).status.success());
    assert!(
        !f.preview_history(&donated, &next, Some(&common))
            .status
            .success()
    );

    put(
        &f.donor,
        "models/example.bin",
        "harmless unreviewed marker\n",
    );
    let suspect = commit(&f.donor, "new unreviewed file");
    let excluded_blob = success(git(&f.donor, &["rev-parse", "HEAD:models/example.bin"]));
    let refused = f.preview_history(&donated, &suspect, Some(filtered));
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stdout).contains("unreviewed model or binary path"));
    assert!(
        !git(&f.target, &["cat-file", "-e", &excluded_blob])
            .status
            .success()
    );
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), head);
}

#[test]
fn newly_merged_official_commits_preserve_both_forks_accepted_filtered_ids() {
    let (f, common) = Fixture::shared_history("later-official");
    put(&f.donor, "docs/release.md", "official release\n");
    let official = commit(&f.donor, "Official release");
    put(
        &f.donor,
        "rslib/src/scheduler/feature.rs",
        "pub fn feature() {}\n",
    );
    // The donor's own attribution text cannot create a watcher record.
    let desktop = commit(
        &f.donor,
        &format!("Scheduler work\n\nFiltered-from: {official}"),
    );
    let report = success(f.preview_history(&common, &desktop, None));
    let proposed = proposed_head(&report);
    let checkpoint = f.checkpoint(proposed);
    let accepted = checkpoint["filtered"].as_str().unwrap();
    success(git(&f.target, &["merge", "--ff-only", proposed]));

    success(git(
        &f.target,
        &[
            "-c",
            "user.name=github-actions[bot]",
            "-c",
            "user.email=41898282+github-actions[bot]@users.noreply.github.com",
            "commit",
            "--allow-empty",
            "-qm",
            &format!("Unrelated target note\n\nFiltered-from: {desktop}"),
        ],
    ));

    // The safe original release arrives later via the independent official sync.
    success(git(
        &f.target,
        &["fetch", "--quiet", f.donor.to_str().unwrap(), &official],
    ));
    success(git(
        &f.target,
        &[
            "merge",
            "--no-ff",
            "-qm",
            "Merge official release",
            "FETCH_HEAD",
        ],
    ));
    let same = success(f.preview_history(&desktop, &desktop, Some(accepted)));
    assert_eq!(f.checkpoint(proposed_head(&same))["filtered"], accepted);

    // A genuinely new official ancestor retains its original identity.
    success(git(
        &f.donor,
        &["switch", "-qc", "next-official", &official],
    ));
    put(&f.donor, "docs/new-release.md", "next official release\n");
    let next_official = commit(&f.donor, "Next official release");
    success(git(
        &f.target,
        &[
            "fetch",
            "--quiet",
            f.donor.to_str().unwrap(),
            &next_official,
        ],
    ));
    success(git(
        &f.target,
        &[
            "merge",
            "--no-ff",
            "-qm",
            "Merge next release",
            "FETCH_HEAD",
        ],
    ));
    success(git(&f.donor, &["switch", "-q", "upstream"]));
    success(git(
        &f.donor,
        &[
            "merge",
            "--no-ff",
            "-qm",
            "Bring the official release into mobile",
            "next-official",
        ],
    ));
    let tip = success(git(&f.donor, &["rev-parse", "HEAD"]));
    let mobile = success(f.source_history("owner/mobile", &desktop, &tip, None));
    let head = proposed_head(&mobile);
    let ck: serde_json::Value = serde_json::from_str(&success(git(
        &f.target,
        &[
            "show",
            &format!("{head}:.ankiquest/source-ports/history/owner/mobile.json"),
        ],
    )))
    .unwrap();
    let filtered = ck["filtered"].as_str().unwrap();
    assert_eq!(ck["previous_filtered"], accepted);
    assert_eq!(
        success(git(&f.target, &["show", "-s", "--format=%P", filtered])),
        format!("{accepted} {next_official}")
    );
    assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());

    // A second accepted checkpoint must retain the first range's mappings.
    success(git(&f.target, &["merge", "--ff-only", head]));
    put(
        &f.donor,
        "docs/next-scheduler.md",
        "after the mobile acceptance\n",
    );
    let follow = commit(&f.donor, "Next scheduler work");
    let again = success(f.source_history("owner/mobile", &tip, &follow, Some(filtered)));
    let newer = proposed_head(&again);
    let meta: serde_json::Value = serde_json::from_str(&success(git(
        &f.target,
        &[
            "show",
            &format!("{newer}:.ankiquest/source-ports/history/owner/mobile.json"),
        ],
    )))
    .unwrap();
    assert_eq!(meta["previous_filtered"], filtered);
    assert_eq!(
        success(git(
            &f.target,
            &[
                "rev-parse",
                &format!("{}^1^1", meta["filtered"].as_str().unwrap())
            ]
        )),
        accepted
    );
}

#[test]
fn an_unreachable_filtered_commit_cannot_be_authorized_by_a_protected_checkpoint_file() {
    let (f, common) = Fixture::shared_history("unreachable-accepted-history");
    put(&f.donor, "docs/legitimate.md", "ordinary source\n");
    let tip = commit(&f.donor, "Source revision");
    let report = success(f.preview_history(&common, &tip, None));
    let checkpoint = f.checkpoint(proposed_head(&report));
    // The proposal's objects exist, but its branch has never been merged.
    put(
        &f.target,
        ".ankiquest/source-ports/history/owner/source.json",
        checkpoint.to_string(),
    );
    let base = commit(&f.target, "Metadata alone");
    let failed = f.source_history("owner/mobile", &common, &tip, None);
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stdout).contains("not reachable"));
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), base);
}

#[test]
fn accepted_checkpoint_endpoints_must_match_their_commits_and_previous_receipt() {
    let (f, common) = Fixture::shared_history("accepted-endpoints");
    put(&f.donor, "docs/first.md", "first source revision\n");
    let first = commit(&f.donor, "First source revision");
    let first_report = success(f.preview_history(&common, &first, None));
    let first_head = proposed_head(&first_report);
    let first_checkpoint = f.checkpoint(first_head);
    success(git(&f.target, &["merge", "--ff-only", first_head]));

    put(&f.donor, "docs/second.md", "second source revision\n");
    let second = commit(&f.donor, "Second source revision");
    let report = success(f.preview_history(&first, &second, first_checkpoint["filtered"].as_str()));
    let head = proposed_head(&report);
    let mut checkpoint = f.checkpoint(head);
    success(git(&f.target, &["merge", "--ff-only", head]));

    let path = ".ankiquest/source-ports/history/owner/source.json";
    checkpoint["from"] = serde_json::json!(common);
    put(&f.target, path, checkpoint.to_string());
    commit(
        &f.target,
        "Record a reachable commit under the wrong source ID",
    );
    let mismatched = f.source_history("owner/mobile", &first, &second, None);
    assert!(!mismatched.status.success());
    assert!(String::from_utf8_lossy(&mismatched.stdout).contains("wrong source revision"));

    // Both endpoints now exist, but the prior accepted receipt ended at first.
    checkpoint["previous_filtered"] = serde_json::json!(common);
    put(&f.target, path, checkpoint.to_string());
    commit(&f.target, "Record an inconsistent previous checkpoint");
    let broken_chain = f.source_history("owner/mobile", &first, &second, None);
    assert!(!broken_chain.status.success());
    assert!(String::from_utf8_lossy(&broken_chain.stdout).contains("different baseline"));
}

#[test]
fn history_conflicts_keep_the_source_side_until_a_human_resolves_them() {
    let (f, common) = Fixture::shared_history("history-conflict");
    let path = "rslib/src/scheduler/conflict.rs";
    put(&f.target, path, "protected choice\n");
    put(
        &f.target,
        ".github/workflows/trusted.yml",
        "name: protected\n",
    );
    let base = commit(&f.target, "protected choice");
    put(&f.donor, path, "donor choice\n");
    let tip = commit(&f.donor, "source choice");
    let report = success(f.preview_history(&common, &tip, None));
    assert!(report.contains("Git found merge conflicts"), "{report}");
    assert!(report.contains(&format!("- `{path}`")), "{report}");
    let protected_workflows = held(&f.target, "HEAD");
    assert!(report.contains(&format!("Target workflows `{protected_workflows}`")));
    assert!(report.contains("Proposed workflows `absent`"));
    assert!(report.contains("- `.github/workflows/trusted.yml`"));
    let head = proposed_head(&report);
    let ck = f.checkpoint(head);
    assert_eq!(
        success(git(&f.target, &["show", "-s", "--format=%P", head])),
        ck["filtered"].as_str().unwrap()
    );
    assert_eq!(
        git(&f.target, &["merge-tree", "--write-tree", &base, head])
            .status
            .code(),
        Some(1)
    );
    assert_eq!(
        success(git(&f.target, &["show", &format!("HEAD:{path}")])),
        "protected choice"
    );
    assert_eq!(
        success(git(&f.target, &["show", &format!("{head}:{path}")])),
        "donor choice"
    );
    assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());
    assert!(success(git(&f.target, &["status", "--porcelain"])).is_empty());
}

#[test]
fn history_preview_identifies_workflows_on_the_actual_clean_merge() {
    let (f, common) = Fixture::shared_history("history-workflow-addition");
    put(
        &f.target,
        ".github/workflows/trusted.yml",
        "name: current\n",
    );
    let base = commit(&f.target, "keep a target workflow");
    put(&f.donor, ".github/workflows/review.yml", "name: new\n");
    let tip = commit(&f.donor, "propose another workflow");
    let report = success(f.preview_history(&common, &tip, None));
    let head = proposed_head(&report);
    let before = held(&f.target, &base);
    let after = held(&f.target, head);
    let source = held(&f.donor, "HEAD");
    assert_ne!(after, source);
    assert!(report.contains(&format!("Target workflows `{before}`")));
    assert!(report.contains(&format!("Proposed workflows `{after}`")));
    assert!(report.contains("- `.github/workflows/review.yml`"));
    assert!(!report.contains("- `.github/workflows/trusted.yml`"));
    assert_eq!(report, success(f.preview_history(&common, &tip, None)));
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), base);
}

#[test]
fn history_preview_identifies_changed_local_actions() {
    // Workflows run the actions and scripts under .github, so a change there
    // alone also needs a reviewed record.
    let (f, common) = Fixture::shared_history("history-action-change");
    put(
        &f.target,
        ".github/workflows/trusted.yml",
        "name: current\n",
    );
    let base = commit(&f.target, "keep a target workflow");
    put(&f.donor, ".github/actions/setup/action.yml", "runs: {}\n");
    let tip = commit(&f.donor, "change a local action");
    let report = success(f.preview_history(&common, &tip, None));
    let head = proposed_head(&report);
    let before = held(&f.target, &base);
    assert!(
        report.contains(&format!("Target workflows `{before}`")),
        "{report}"
    );
    assert!(
        report.contains("- `.github/actions/setup/action.yml`"),
        "{report}"
    );
    assert_ne!(before, held(&f.target, head));
}

#[test]
fn history_preview_identifies_changed_submodule_urls() {
    // CI checks out the submodules .gitmodules names, so a changed URL alone
    // also needs a reviewed record.
    let (f, common) = Fixture::shared_history("history-gitmodules-change");
    put(
        &f.target,
        ".github/workflows/trusted.yml",
        "name: current\n",
    );
    let base = commit(&f.target, "keep a target workflow");
    put(
        &f.donor,
        ".gitmodules",
        "[submodule \"ftl\"]\n\tpath = ftl\n\turl = https://example.com/ftl.git\n",
    );
    let tip = commit(&f.donor, "change a submodule URL");
    let report = success(f.preview_history(&common, &tip, None));
    let head = proposed_head(&report);
    let before = held(&f.target, &base);
    assert!(
        report.contains(&format!("Target workflows `{before}`")),
        "{report}"
    );
    assert!(report.contains("- `.gitmodules`"), "{report}");
    assert_ne!(before, held(&f.target, head));
}

#[test]
fn history_previews_leave_other_sources_checkpoints_owned_by_the_target() {
    let (f, common) = Fixture::shared_history("history-owned-checkpoints");
    let marker = ".ankiquest/source-ports/history/other/source.json";
    let reviewed = serde_json::json!({"source":"other/source","filter":"full-tree-v1",
        "from":common,"to":common,"base":common,"previous_filtered":common,"filtered":common})
    .to_string();
    put(&f.target, marker, &reviewed);
    let target_head = commit(&f.target, "review an independent source");
    put(&f.donor, marker, "an independently changed checkpoint\n");
    let donor_head = commit(&f.donor, "source edits shared watcher metadata");
    let result = f.preview_history(&common, &donor_head, None);
    assert!(
        !result.status.success(),
        "donor may not change watcher-owned checkpoints"
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("watcher-owned metadata"));
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), target_head);
    assert_eq!(
        success(git(&f.target, &["show", &format!("HEAD:{marker}")])),
        reviewed
    );
}

#[test]
fn clean_source_applies_conflicts_remain_for_review_and_donor_history_stays_out() {
    let f = Fixture::new("separate");
    put(
        &f.donor,
        "rslib/src/scheduler/ok.rs",
        "pub const NEW: i32 = 1;\n",
    );
    put(
        &f.donor,
        "rslib/src/scheduler/conflict.rs",
        "changed at source\n",
    );
    put(
        &f.donor,
        "rslib/src/scheduler/weights/ignored.rs",
        "restricted fixture\n",
    );
    put(&f.donor, "model.bin", [0, 255, 1]);
    put(
        &f.donor,
        "qt/aqt/donation_campaign.py",
        "separately reviewed feature\n",
    );
    put(
        &f.donor,
        ".github/workflows/ignored.yml",
        "name: source workflow\n",
    );
    let tip = commit(&f.donor, "source update");
    let blocked = success(git(&f.donor, &["rev-parse", "HEAD:model.bin"]));
    let report = success(f.preview(&f.from, &tip, false));
    assert!(
        report.contains(
            "1 source files applied cleanly, 0 already match, and 1 need a human port. 4 paths"
        ),
        "{report}"
    );
    assert_eq!(
        success(git(
            &f.target,
            &["show", ":rslib/src/scheduler/conflict.rs"]
        )),
        "local implementation"
    );
    assert_eq!(
        success(git(&f.target, &["show", ":rslib/src/scheduler/ok.rs"])),
        "pub const NEW: i32 = 1;"
    );
    let patch = success(git(
        &f.target,
        &[
            "show",
            &format!(":.ankiquest/source-ports/owner-source-{tip}.patch"),
        ],
    ));
    assert!(patch.contains("+changed at source"));
    assert!(!patch.contains("restricted"));
    assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());
    assert!(
        !git(&f.target, &["cat-file", "-e", &blocked])
            .status
            .success()
    );
    assert!(!success(git(&f.target, &["diff", "--cached", "--name-only"])).contains(".github/"));
}

#[test]
fn dense_numeric_source_is_rejected_for_all_supported_literal_forms() {
    let f = Fixture::new("numeric-limits");
    for (number, separator) in [
        ("1.0f32", ","),
        ("1_f32", ";"),
        ("3i8", " "),
        ("0x0f_u32", "\n"),
        ("1.5", "\n\t"),
    ] {
        let text = std::iter::repeat_n(number, 300)
            .collect::<Vec<_>>()
            .join(separator);
        put(&f.donor, "rslib/src/scheduler/samples.rs", text);
        let tip = commit(&f.donor, "source sample");
        let result = f.preview(&f.from, &tip, false);
        assert!(
            !result.status.success(),
            "{number} should require manual inspection"
        );
        assert!(success(git(&f.target, &["diff", "--cached", "--name-only"])).is_empty());
    }
}

#[test]
fn encoded_data_wrapped_across_lines_or_quoted_as_hex_is_rejected() {
    let f = Fixture::new("encoded-limits");

    // Pseudo-random characters, so the samples look like real encoded weights.
    let mut state: u32 = 7;
    let mut line = |alphabet: &[u8], len: usize| {
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                alphabet[(state >> 16) as usize % alphabet.len()] as char
            })
            .collect::<String>()
    };
    let base64 = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let hex = b"0123456789abcdef";

    // MIME-wrapped base64, bare and as quoted string chunks.
    let wrapped = (0..100)
        .map(|_| line(base64, 76))
        .collect::<Vec<_>>()
        .join("\n");
    let quoted = (0..100)
        .map(|_| format!("    \"{}\",", line(base64, 76)))
        .collect::<Vec<_>>()
        .join("\n");
    // f32 bit patterns written as unprefixed hex strings.
    let words = (0..300)
        .map(|_| format!("\"{}\"", line(hex, 8)))
        .collect::<Vec<_>>()
        .join(", ");
    let mut accepted = vec![];
    for (name, text) in [("wrapped", wrapped), ("quoted", quoted), ("hex", words)] {
        put(&f.donor, "rslib/src/scheduler/samples.rs", text);
        let tip = commit(&f.donor, "source sample");
        if f.preview(&f.from, &tip, false).status.success() {
            accepted.push(name);
        }
        success(git(&f.target, &["read-tree", "HEAD"]));
    }
    assert!(accepted.is_empty(), "accepted encoded data: {accepted:?}");
}

#[test]
fn a_draft_bounds_the_combined_size_of_individually_small_source_files() {
    let f = Fixture::new("total-limit");
    for n in 0..24 {
        put(
            &f.donor,
            &format!("rslib/src/scheduler/sample_{n}.rs"),
            format!("// {n}\n{}", "// explanatory source line\n".repeat(3300)),
        );
    }
    let tip = commit(&f.donor, "a large set of small source files");
    let out = f.preview(&f.from, &tip, false);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("total"));
    assert!(success(git(&f.target, &["diff", "--cached", "--name-only"])).is_empty());
}

#[test]
fn each_source_commit_keeps_its_author_and_the_target_keeps_its_own_history() {
    let f = Fixture::new("authored-range");
    let base = success(git(&f.target, &["rev-parse", "HEAD"]));
    let mut tips = Vec::new();
    for (author, email, file) in [
        ("First author", "one@example.org", "one"),
        ("Second author", "two@example.org", "two"),
    ] {
        put(
            &f.donor,
            &format!("rslib/src/scheduler/{file}.rs"),
            format!("pub fn {file}() {{}}\n"),
        );
        success(git(&f.donor, &["add", "-A"]));
        success(git(
            &f.donor,
            &[
                "commit",
                "-qm",
                file,
                "--author",
                &format!("{author} <{email}>"),
            ],
        ));
        tips.push(success(git(&f.donor, &["rev-parse", "HEAD"])));
    }
    let report = success(f.preview(&f.from, &tips[1], false));
    let head = report
        .lines()
        .find_map(|line| line.strip_prefix("Filtered head: "))
        .expect("filtered commit ID");
    let history = success(git(
        &f.target,
        &[
            "log",
            "--reverse",
            "--format=%an <%ae> %s",
            &format!("{base}..{head}"),
        ],
    ));
    let lines: Vec<_> = history.lines().collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "First author <one@example.org> one");
    assert_eq!(lines[1], "Second author <two@example.org> two");
    assert!(lines[2].contains("record source checkpoint"));
    let checkpoint = success(git(
        &f.target,
        &[
            "show",
            &format!("{head}:.ankiquest/source-ports/checkpoints/owner/source.json"),
        ],
    ));
    let checkpoint: serde_json::Value = serde_json::from_str(&checkpoint).unwrap();
    assert_eq!(checkpoint["from"], f.from);
    assert_eq!(checkpoint["to"], tips[1]);
    assert_eq!(success(git(&f.target, &["rev-parse", "HEAD"])), base);
    for source in tips {
        assert!(
            !git(&f.target, &["cat-file", "-e", &source])
                .status
                .success()
        );
    }
}

#[test]
fn a_filtered_merge_keeps_both_parents_and_the_side_branch_review_patch() {
    let f = Fixture::new("source-merge");
    let base = success(git(&f.target, &["rev-parse", "HEAD"]));
    success(git(&f.donor, &["checkout", "-q", "-b", "side"]));
    put(
        &f.donor,
        "rslib/src/scheduler/conflict.rs",
        "side branch update\n",
    );
    let side = commit(&f.donor, "the side edit");
    success(git(&f.donor, &["checkout", "-q", "master"]));
    put(&f.donor, "rslib/src/scheduler/main.rs", "pub fn top() {}\n");
    commit(&f.donor, "the main edit");
    success(git(
        &f.donor,
        &["merge", "-q", "--no-ff", "side", "-m", "merge the side"],
    ));
    let tip = success(git(&f.donor, &["rev-parse", "HEAD"]));
    let report = success(f.preview(&f.from, &tip, false));
    let head = report
        .lines()
        .find_map(|s| s.strip_prefix("Filtered head: "))
        .unwrap();
    let parents = success(git(
        &f.target,
        &["show", "-s", "--format=%P", &format!("{head}^")],
    ));
    let parents: Vec<_> = parents.split_whitespace().collect();
    assert_eq!(parents.len(), 2);
    for (parent, subject) in parents.iter().zip(["the main edit", "the side edit"]) {
        assert_eq!(
            success(git(&f.target, &["show", "-s", "--format=%s", parent])),
            subject
        );
        assert_eq!(
            success(git(&f.target, &["rev-parse", &format!("{parent}^")])),
            base
        );
    }
    let path = format!("{head}:.ankiquest/source-ports/owner-source-{side}.patch");
    assert!(success(git(&f.target, &["show", &path])).contains("+side branch update"));
    let files = success(git(
        &f.target,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            head,
            ".ankiquest/source-ports",
        ],
    ));
    let patches: Vec<_> = files
        .lines()
        .filter(|name| name.ends_with(".patch"))
        .collect();
    assert_eq!(patches.len(), 1, "{patches:?}");
    assert!(report.contains("1 need a human port"), "{report}");
    assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());
}

#[test]
fn a_merge_from_upstream_keeps_only_the_forks_own_changes() {
    check_upstream_merge(false);
}

#[test]
fn a_second_fork_skips_only_source_commits_accepted_through_a_target_checkpoint() {
    let f = Fixture::new("a-second-fork");
    put(&f.donor, "rslib/src/scheduler/shared.rs", "shared\n");
    let shared = commit(&f.donor, "implemented on both forks");
    let mobile = f.root.join("mobile");
    success(git(
        &f.root,
        &[
            "clone",
            "-q",
            "--no-local",
            f.donor.to_str().unwrap(),
            mobile.to_str().unwrap(),
        ],
    ));
    put(&mobile, "rslib/src/scheduler/mobile.rs", "mobile only\n");
    let extra = commit(&mobile, "only on mobile");
    success(git(
        &f.target,
        &[
            "-c",
            "user.name=github-actions[bot]",
            "-c",
            "user.email=41898282+github-actions[bot]@users.noreply.github.com",
            "commit",
            "--allow-empty",
            "-qm",
            &format!("ordinary development\n\nSource-Port-Commit: {extra}"),
        ],
    ));
    let original_effect = success(f.preview(&f.from, &shared, false));
    let accepted = original_effect
        .lines()
        .find_map(|s| s.strip_prefix("Filtered head: "))
        .unwrap();
    success(git(&f.target, &["read-tree", "HEAD"]));
    let preview_mobile = || {
        let out = success(
            Command::new(env!("CARGO_BIN_EXE_source-watch"))
                .arg("preview")
                .arg(&mobile)
                .arg(&f.target)
                .args([&f.from, &extra, "owner/mobile"])
                .output()
                .unwrap(),
        );
        let tip = out
            .lines()
            .find_map(|s| s.strip_prefix("Filtered head: "))
            .unwrap();
        success(git(
            &f.target,
            &["log", "--format=%s", &format!("HEAD..{tip}")],
        ))
    };
    // An unmerged proposal in the object database grants no credit.
    let pending = preview_mobile();
    assert!(pending.contains("implemented on both forks") && pending.contains("only on mobile"));
    success(git(&f.target, &["read-tree", "HEAD"]));
    success(git(
        &f.target,
        &[
            "merge",
            "-q",
            "--no-ff",
            accepted,
            "-m",
            "accept filtered source",
        ],
    ));
    let merged = preview_mobile();
    assert!(!merged.contains("implemented on both forks"), "{merged}");
    assert!(merged.contains("only on mobile"), "{merged}");
    for original in [&shared, &extra] {
        assert!(
            !git(&f.target, &["cat-file", "-e", original])
                .status
                .success()
        );
    }
}

#[test]
fn a_merge_from_an_upstream_branch_with_a_fork_commit_skips_shared_history() {
    check_upstream_merge(true);
}

fn check_upstream_merge(with_side_change: bool) {
    let f = Fixture::new(if with_side_change {
        "upstream-with-fork-side-change"
    } else {
        "upstream-already-on-target"
    });
    let path = "rslib/src/scheduler/upstream.rs";
    let resolved = "rslib/src/scheduler/adjustment.rs";
    put(&f.target, resolved, "initial\n");
    let common = commit(&f.target, "common upstream");
    success(git(
        &f.donor,
        &["fetch", f.target.to_str().unwrap(), &common],
    ));
    success(git(&f.donor, &["checkout", "-q", "-B", "master", &common]));

    put(&f.target, path, "upstream implementation\n");
    put(&f.target, resolved, "upstream adjustment\n");
    let upstream = commit(&f.target, "already landed upstream");
    put(&f.target, path, "later target implementation\n");
    let base = commit(&f.target, "target evolved independently");

    put(&f.donor, "rslib/src/scheduler/fork.rs", "fork only\n");
    put(&f.donor, resolved, "fork adjustment\n");
    commit(&f.donor, "fork change");
    success(git(
        &f.donor,
        &["fetch", f.target.to_str().unwrap(), &upstream],
    ));
    let side_path = "rslib/src/scheduler/side.rs";
    let side = if with_side_change {
        success(git(&f.donor, &["checkout", "-qb", "side", &upstream]));
        put(
            &f.donor,
            side_path,
            "maintainer change on the upstream branch\n",
        );
        let revision = commit(&f.donor, "fork contribution after upstream");
        success(git(&f.donor, &["checkout", "-q", "master"]));
        revision
    } else {
        upstream
    };
    assert!(
        !git(&f.donor, &["merge", "--no-ff", "--no-commit", &side])
            .status
            .success()
    );
    put(&f.donor, resolved, "a deliberate merge resolution\n");
    let tip = commit(&f.donor, "integrate the upstream work");

    // The production job starts with a one-commit target checkout.
    let remote = f.root.join("target-origin");
    fs::rename(&f.target, &remote).unwrap();
    success(git(
        &f.root,
        &[
            "clone",
            "-q",
            "--no-local",
            "--depth=1",
            remote.to_str().unwrap(),
            "target",
        ],
    ));
    assert_eq!(
        success(git(&f.target, &["rev-parse", "--is-shallow-repository"])),
        "true"
    );

    let report = success(f.preview(&common, &tip, false));
    let head = report
        .lines()
        .find_map(|s| s.strip_prefix("Filtered head: "))
        .unwrap();
    let subjects = success(git(
        &f.target,
        &["log", "--format=%s", &format!("{base}..{head}")],
    ));
    assert!(!subjects.contains("already landed upstream"), "{subjects}");
    assert!(subjects.contains("fork change") && subjects.contains("integrate the upstream work"));
    if with_side_change {
        assert!(subjects.contains("fork contribution after upstream"));
        assert_eq!(
            success(git(&f.target, &["show", &format!("{head}:{side_path}")])),
            "maintainer change on the upstream branch"
        );
    }
    assert_eq!(
        success(git(&f.target, &["show", &format!("{head}:{path}")])),
        "later target implementation"
    );
    assert_eq!(
        success(git(
            &f.target,
            &["show", &format!("{head}:rslib/src/scheduler/fork.rs")]
        )),
        "fork only"
    );
    let changes = success(git(&f.target, &["diff", &base, head]));
    assert!(
        !changes.contains("later target implementation") && !changes.contains(path),
        "{changes}"
    );
    assert!(
        changes.contains("a deliberate merge resolution"),
        "{changes}"
    );
    assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());
}

#[test]
fn coauthor_trailers_keep_credit_without_copying_the_source_body() {
    let f = Fixture::new("coauthors");
    put(
        &f.donor,
        "rslib/src/scheduler/credit.rs",
        "pub fn credit() {}\n",
    );
    let tip = commit(
        &f.donor,
        "source subject\n\nPrivate working notes.\n\nCo-authored-by: First Person <first@example.org>\nCo-authored-by: Second Person <second@example.org>\nReviewed-by: Another Person <other@example.org>",
    );
    let report = success(f.preview(&f.from, &tip, false));
    let head = report
        .lines()
        .find_map(|s| s.strip_prefix("Filtered head: "))
        .unwrap();
    let body = success(git(
        &f.target,
        &["show", "-s", "--format=%B", &format!("{head}^")],
    ));
    assert!(body.contains("Co-authored-by: First Person <first@example.org>"));
    assert!(body.contains("Co-authored-by: Second Person <second@example.org>"));
    assert!(!body.contains("Private working notes") && !body.contains("Reviewed-by"));
    assert!(body.contains(&format!("Source-Port-Commit: {tip}")));
}

#[test]
fn malformed_source_credit_is_reported_and_valid_credits_survive() {
    let f = Fixture::new("invalid-coauthor");
    let path = "rslib/src/scheduler/credit.rs";
    put(&f.donor, path, "pub fn credit() {}\n");
    let invalid = "Missing address @example [untrusted](example.invalid)";
    let long_name = "Long name ".repeat(40);
    let tip = commit(
        &f.donor,
        &format!(
            "source subject\n\nCo-authored-by: First <first@example.org>\nCo-authored-by: {invalid}\nCo-authored-by:\nCo-authored-by: {long_name}<other@example.org>\nCo-authored-by: Last <last@example.org>"
        ),
    );
    let next = commit(&f.donor, "next source commit");
    let report = success(f.preview(&f.from, &next, false));
    let head = report
        .lines()
        .find_map(|line| line.strip_prefix("Filtered head: "))
        .unwrap();
    let original = format!("{head}^^");
    let body = success(git(&f.target, &["show", "-s", "--format=%B", &original]));
    assert_eq!(
        body,
        format!(
            "source subject\n\nCo-authored-by: First <first@example.org>\nCo-authored-by: Last <last@example.org>\nSource-Port-Commit: {tip}"
        )
    );
    assert_eq!(
        success(git(&f.target, &["show", &format!("{head}:{path}")])),
        "pub fn credit() {}"
    );
    assert!(report.contains(&format!("https://github.com/owner/source/commit/{tip}")));
    for number in [2, 3, 4] {
        assert!(report.contains(&format!("trailer {number} ")), "{report}");
    }
    assert!(!report.contains(invalid) && !report.contains(&long_name));
    assert!(
        success(git(
            &f.target,
            &["show", "-s", "--format=%B", &format!("{head}^")]
        ))
        .contains(&format!("Source-Port-Commit: {next}"))
    );
}

#[test]
fn omitted_credit_details_stay_bounded() {
    let f = Fixture::new("many-bad-credits");
    let bad = "Co-authored-by: Incomplete\n".repeat(300);
    let tip = commit(
        &f.donor,
        &format!("source subject\n\n{bad}Co-authored-by: Last <last@example.org>"),
    );
    let report = success(f.preview(&f.from, &tip, false));
    assert!(
        report.contains("300 co-author trailers omitted"),
        "{report}"
    );
    assert!(report.len() < 5000 && !report.contains("Incomplete"));
    let head = report
        .lines()
        .find_map(|line| line.strip_prefix("Filtered head: "))
        .unwrap();
    let body = success(git(
        &f.target,
        &["show", "-s", "--format=%B", &format!("{head}^")],
    ));
    assert!(body.contains("Co-authored-by: Last <last@example.org>"));
}

#[test]
fn oversized_credit_leaves_room_for_a_later_valid_credit() {
    let f = Fixture::new("credit-budget");
    let prefix = "Co-authored-by: ";
    let suffix = " <team@example.org>\n";
    let credit = format!(
        "{prefix}{}{suffix}",
        "N".repeat(255 - prefix.len() - suffix.len())
    );
    let first = credit.repeat(64); // 64 bytes remain in the 16 KiB commit budget.
    let wide = format!("{prefix}{}{suffix}", "W".repeat(90));
    let last = "Co-authored-by: Last <last@example.org>";
    let tip = commit(&f.donor, &format!("source subject\n\n{first}{wide}{last}"));
    let report = success(f.preview(&f.from, &tip, false));
    let head = report
        .lines()
        .find_map(|line| line.strip_prefix("Filtered head: "))
        .unwrap();
    let body = success(git(
        &f.target,
        &["show", "-s", "--format=%B", &format!("{head}^")],
    ));
    assert_eq!(body.matches(&credit).count(), 64);
    assert!(body.contains(last) && !body.contains(&wide));
    assert!(
        report.contains("trailer 65 (commit credit limit)"),
        "{report}"
    );
}

#[test]
fn external_library_stays_a_reviewable_patch() {
    let f = Fixture::new("external");
    put(&f.donor, "src/lib.rs", "pub fn scheduler() {}\n");
    let tip = commit(&f.donor, "external library");
    let report = success(f.preview(&f.from, &tip, true));
    assert!(report.contains("`src/lib.rs`"));
    assert_eq!(
        success(git(&f.target, &["diff", "--cached", "--name-only"])),
        format!(
            ".ankiquest/source-ports/checkpoints/owner/source.json\n.ankiquest/source-ports/owner-source-{tip}.patch"
        )
    );
    assert!(
        success(git(
            &f.target,
            &[
                "show",
                &format!(":.ankiquest/source-ports/owner-source-{tip}.patch")
            ]
        ))
        .contains("+pub fn scheduler() {}")
    );
}

#[test]
fn non_source_content_and_rewritten_history_leave_the_target_clean() {
    let f = Fixture::new("rejected");
    put(
        &f.donor,
        "rslib/src/scheduler/a.rs",
        "pub const OK: bool = true;\n",
    );
    for data in [
        vec![0, 255, 1],
        b"version https://git-lfs.github.com/spec/v1\n".to_vec(),
        vec![b'A'; 500],
        "0.034,".repeat(300).into_bytes(),
        vec![b' '; 2 * 1024 * 1024 + 1],
    ] {
        put(&f.donor, "rslib/src/scheduler/z.rs", data);
        let tip = commit(&f.donor, "invalid source");
        let out = f.preview(&f.from, &tip, false);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("refused non-source or oversized"));
        assert_eq!(
            success(git(&f.target, &["diff", "--cached", "--name-only"])),
            ""
        );
        assert!(!git(&f.target, &["cat-file", "-e", &tip]).status.success());
    }
    let tip = success(git(&f.donor, &["rev-parse", "HEAD"]));
    let out = f.preview(&tip, &f.from, false);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("no longer descends"));
}

#[cfg(unix)]
fn offline_report(f: &Fixture, remote: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_source-watch"))
        .current_dir(&f.root)
        .args(["report", "watched.json", "owner/control", "summary", "work"])
        .env("FIXTURE", &f.root)
        .env(
            "PATH",
            format!(
                "{}:{}",
                f.root.join("bin").display(),
                std::env::var("PATH").unwrap()
            ),
        )
        .env("GIT_CONFIG_COUNT", "2")
        .env(
            "GIT_CONFIG_KEY_0",
            format!("url.file://{}.insteadOf", remote.display()),
        )
        .env("GIT_CONFIG_VALUE_0", "https://github.com/owner/target.git")
        .env(
            "GIT_CONFIG_KEY_1",
            format!("url.file://{}.insteadOf", f.donor.display()),
        )
        .env("GIT_CONFIG_VALUE_1", "https://github.com/owner/source.git")
        .output()
        .unwrap()
}

#[cfg(unix)]
#[test]
fn history_job_recovers_the_exact_proposal_after_both_branches_move() {
    use std::os::unix::fs::PermissionsExt;

    let (f, common) = Fixture::shared_history("history-publication");
    put(&f.target, "protected.md", "protected target work\n");
    let base = commit(&f.target, "protected work");
    let remote = f.root.join("target.git");
    success(git(
        &f.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            f.target.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    ));
    let path = "rslib/src/scheduler/publication.rs";
    put(&f.donor, path, "pub const VALUE: usize = 2;\n");
    let tip = commit(&f.donor, "proposed source");
    let blob = success(git(&f.donor, &["rev-parse", &format!("HEAD:{path}")]));
    put(&f.root, "source-blob", &blob);
    success(git(&f.donor, &["config", "uploadpack.allowFilter", "true"]));
    success(git(
        &f.donor,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    ));
    let config = serde_json::json!([{"source":"owner/source","ref":"main","kind":"branch","mode":"history","target":"owner/target","reviewed":common,"why":"Test."}]);
    put(&f.root, "watched.json", config.to_string());
    put(
        &f.root,
        "bin/gh",
        r#"#!/bin/sh
set -eu
case "$*" in
  *'graphql'*)
    blob=$(cat "$FIXTURE/source-blob")
    size=$(git -C "$FIXTURE/donor" cat-file -s "$blob")
    printf '{"b0":{"oid":"%s","byteSize":%s,"isBinary":false}}' "$blob" "$size" ;;
  *'repos/owner/source/commits/main'*) git -C "$FIXTURE/donor" rev-parse HEAD ;;
  *'repos/owner/target/commits/master'*) git -C "$FIXTURE/target.git" rev-parse master ;;
  *'.default_branch'*) echo master ;;
  *'pulls?head='*) : ;;
  *'history/owner/source.json?ref='*)
    for arg do case "$arg" in *'?ref='*) rev=${arg##*=} ;; esac; done
    git -C "$FIXTURE/target.git" show "$rev:.ankiquest/source-ports/history/owner/source.json" 2>/dev/null ||
      { echo 'gh: Not Found (HTTP 404)' >&2; exit 1; } ;;
  *'compare/'*) echo ahead ;;
  *'repos/owner/target/pulls'*)
    case "$*" in *'draft=true'*) ;; *) exit 70 ;; esac
    if [ ! -f "$FIXTURE/accept-pr" ]; then echo 'temporary PR failure' >&2; exit 1; fi
    echo 'https://github.com/owner/target/pull/12' ;;
  *'.has_issues'*) echo true ;;
  *'issues?state=open'*) : ;;
  *) echo 'unexpected offline API call' >&2; exit 1 ;;
esac
"#,
    );
    fs::set_permissions(f.root.join("bin/gh"), fs::Permissions::from_mode(0o755)).unwrap();
    let refused = offline_report(&f, &remote);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stdout).contains("temporary PR failure"),
        "{}",
        String::from_utf8_lossy(&refused.stdout)
    );
    let branch = "refs/heads/source-history/owner/source-bootstrap";
    let first = success(git(&remote, &["rev-parse", branch]));
    assert_eq!(
        success(git(&remote, &["rev-parse", &format!("{first}^1")])),
        base
    );
    assert!(!git(&remote, &["cat-file", "-e", &tip]).status.success());

    commit(&f.donor, "new source work");
    let latest = commit(&f.target, "new protected work");
    success(git(
        &f.target,
        &["push", "--quiet", remote.to_str().unwrap(), "HEAD:master"],
    ));
    put(&f.root, "accept-pr", "yes");
    success(offline_report(&f, &remote));
    assert_eq!(success(git(&remote, &["rev-parse", branch])), first);
    assert_eq!(success(git(&remote, &["rev-parse", "master"])), latest);
    assert!(
        fs::read_to_string(f.root.join("summary"))
            .unwrap()
            .contains("filtered history draft https://github.com/owner/target/pull/12")
    );
}

#[cfg(unix)]
#[test]
fn retries_after_branch_creation_without_rewriting_history_or_publishing_donor_objects() {
    use std::os::unix::fs::PermissionsExt;

    let f = Fixture::new("publish-retry");
    put(
        &f.donor,
        "rslib/src/scheduler/scheduler.rs",
        "pub const PROPOSED: bool = true;\n",
    );
    put(&f.donor, "model.bin", [0, 255, 1]);
    let tip = commit(&f.donor, "proposed source");
    let blocked = success(git(&f.donor, &["rev-parse", "HEAD:model.bin"]));
    put(
        &f.root,
        "source-blob",
        success(git(
            &f.donor,
            &["rev-parse", "HEAD:rslib/src/scheduler/scheduler.rs"],
        )),
    );
    let base = success(git(&f.target, &["rev-parse", "HEAD"]));
    let remote = f.root.join("target.git");
    success(git(
        &f.root,
        &[
            "clone",
            "--bare",
            "--no-local",
            f.target.to_str().unwrap(),
            remote.to_str().unwrap(),
        ],
    ));
    success(git(&f.donor, &["config", "uploadpack.allowFilter", "true"]));
    success(git(
        &f.donor,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    ));
    let config = serde_json::json!([{"source":"owner/source","ref":"main","kind":"branch","mode":"draft","apply":"tree","target":"owner/target","reviewed":f.from,"why":"Test."}]);
    put(&f.root, "watched.json", config.to_string());
    put(&f.root, "source-tip", &tip);
    put(
        &f.root,
        "bin/gh",
        r#"#!/bin/sh
set -eu
case "$*" in
  *'graphql'*)
      git -C "$FIXTURE/donor" cat-file -s "$(cat "$FIXTURE/source-blob")" > "$FIXTURE/probed-size"
      printf '{"b0":{"oid":"%s","byteSize":%s,"isBinary":%s}}' "$(cat "$FIXTURE/source-blob")" "$(cat "$FIXTURE/probed-size")" "$(cat "$FIXTURE/binary")" ;;
  *'repos/owner/source/commits/main'*) cat "$FIXTURE/source-tip" ;;
  *'.default_branch'*) echo master ;;
  *'pulls?head='*) if [ -f "$FIXTURE/open" ]; then cat "$FIXTURE/open"; fi ;;
  *'checkpoints/owner/source.json?ref=master'*) echo 'gh: Not Found (HTTP 404)' >&2; exit 1 ;;
  *'checkpoints/owner/source.json?ref='*) cat "$FIXTURE/orphan.json" ;;
  *'repos/owner/source/compare/'*) if [ -f "$FIXTURE/open" ]; then echo diverged; else echo ahead; fi ;;
  *'repos/owner/target/compare/'*) echo ahead ;;
  *'repos/owner/target/pulls'*)
      case "$*" in *'draft=true'*) ;; *) exit 70 ;; esac
      if [ ! -f "$FIXTURE/orphan.json" ]; then echo 'simulated temporary failure' >&2; exit 1; fi
      echo 'https://github.com/owner/target/pull/17' ;;
  *'.has_issues'*) echo true ;;
  *'issues?state=open'*) : ;;
  *) echo "unexpected fixture request" >&2; exit 1 ;;
esac
"#,
    );
    fs::set_permissions(f.root.join("bin/gh"), fs::Permissions::from_mode(0o755)).unwrap();
    let run = || offline_report(&f, &remote);
    success(git(
        &f.donor,
        &["config", "uploadpack.allowFilter", "false"],
    ));
    let unfiltered = run();
    assert!(!unfiltered.status.success());
    assert!(
        String::from_utf8_lossy(&unfiltered.stdout)
            .contains("did not advertise filtered Git fetches")
    );
    success(git(&f.donor, &["config", "uploadpack.allowFilter", "true"]));
    put(&f.root, "binary", "true");
    let classified_binary = run();
    assert!(!classified_binary.status.success());
    assert!(String::from_utf8_lossy(&classified_binary.stdout).contains("before fetching blobs"));
    let source_blob = fs::read_to_string(f.root.join("source-blob")).unwrap();
    // Disable network access during the object lookup so the lookup itself
    // cannot fetch the missing blob from the source.
    let donor = f.root.join("work.owner-source.donor");
    assert!(
        !Command::new("git")
            .current_dir(&donor)
            .env("GIT_ALLOW_PROTOCOL", "")
            .args(["cat-file", "-e", &source_blob])
            .status()
            .unwrap()
            .success()
    );
    put(&f.root, "binary", "false");
    let first = run();
    assert!(!first.status.success());
    assert!(
        String::from_utf8_lossy(&first.stdout).contains("simulated temporary failure"),
        "{}",
        String::from_utf8_lossy(&first.stdout)
    );
    let branch = format!("refs/heads/source-port/owner/source-{}", f.from);
    let pushed = success(git(&remote, &["rev-parse", &branch]));
    assert_eq!(
        success(git(&remote, &["rev-parse", &format!("{pushed}~2")])),
        base
    );
    let marker = success(git(
        &remote,
        &[
            "show",
            &format!("{pushed}:.ankiquest/source-ports/checkpoints/owner/source.json"),
        ],
    ));
    put(&f.root, "orphan.json", marker);
    // Both sides move before the retry. Reproduce the original proposal.
    let later = commit(&f.donor, "later, unreviewed source");
    put(&f.root, "source-tip", later);
    commit(&f.target, "later target commit");
    success(git(
        &f.target,
        &["push", "-q", remote.to_str().unwrap(), "HEAD:master"],
    ));
    success(run());
    assert_eq!(success(git(&remote, &["rev-parse", &branch])), pushed);
    assert!(!git(&remote, &["cat-file", "-e", &tip]).status.success());
    assert!(!git(&remote, &["cat-file", "-e", &blocked]).status.success());
    assert!(
        fs::read_to_string(f.root.join("summary"))
            .unwrap()
            .contains("draft https://github.com/owner/target/pull/17")
    );
    put(&f.root, "open", serde_json::json!({"state":"open","head":{"sha":pushed},"html_url":"https://github.com/owner/target/pull/17"}).to_string());
    let rewritten = run();
    assert!(!rewritten.status.success());
    assert!(
        String::from_utf8_lossy(&rewritten.stdout)
            .contains("source no longer descends from the pending draft")
    );
}

#[test]
fn accepts_only_the_existing_deterministic_rng_table() {
    let f = Fixture::new("rng");
    let path = "rslib/src/rwkv/engine.rs";
    let numbers = (0..624)
        .map(|n| n.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let table = format!(
        "const TORCH_ID_RNG_INITIAL_STATE: [u32; TORCH_ID_RNG_STATE_LEN] = [\n{numbers},\n];"
    );
    put(&f.donor, path, &table);
    put(&f.target, path, &table);
    let from = commit(&f.donor, "existing deterministic RNG constants");
    commit(&f.target, "trusted copy of the RNG");
    put(
        &f.donor,
        path,
        format!("{table}\npub fn ordinary_source() {{}}\n"),
    );
    let tip = commit(&f.donor, "edit code around the same RNG");
    success(f.preview(&from, &tip, false));
    success(git(&f.target, &["read-tree", "HEAD"]));
    for changed in [
        table.replace("201, 202", "201, 902"),
        format!("{table}\nconst OTHER: &[u32] = &[{numbers}];"),
    ] {
        put(&f.donor, path, changed);
        let tip = commit(&f.donor, "new dense data requires review");
        let out = f.preview(&from, &tip, false);
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("refused non-source or oversized"));
        assert_eq!(
            success(git(&f.target, &["diff", "--cached", "--name-only"])),
            ""
        );
    }
}
