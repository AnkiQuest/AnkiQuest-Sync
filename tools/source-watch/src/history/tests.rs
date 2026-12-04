// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;
use crate::watched::Apply;
use crate::workspace::Role;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Repos {
    root: PathBuf,
    donor: PathBuf,
    target: PathBuf,
    base: String,
}

fn git(path: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=Original Author",
            "-c",
            "user.email=author@example.org",
            "-c",
            "commit.gpgSign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl Repos {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("full-history-{}-{name}", std::process::id()));
        let donor = root.join("donor");
        let target = root.join("target");
        fs::create_dir_all(&donor).unwrap();
        git(&donor, &["init", "-qb", "master"]);
        fs::write(donor.join("readme"), "upstream\n").unwrap();
        git(&donor, &["add", "--", "readme"]);
        git(&donor, &["commit", "-qm", "Common upstream revision"]);
        let base = git(&donor, &["rev-parse", "HEAD"]);
        git(&root, &["clone", "-q", "--no-local", "donor", "target"]);
        Self {
            root,
            donor,
            target,
            base,
        }
    }

    fn file(&self, path: &str, data: &[u8]) {
        let path = self.donor.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, data).unwrap();
    }

    fn commit(&self, message: &str) -> String {
        git(&self.donor, &["add", "-A"]);
        git(&self.donor, &["commit", "-qm", message]);
        git(&self.donor, &["rev-parse", "HEAD"])
    }

    fn build(
        &self,
        from: &str,
        tip: &str,
        expected: Option<&str>,
        blocked: &BTreeSet<String>,
        source: &str,
    ) -> Result<History, String> {
        rebuild(
            &Git::new(&self.donor, Role::Donor),
            &Git::new(&self.target, Role::Target),
            from,
            tip,
            expected,
            &Filter {
                source,
                apply: Apply::Tree,
                github: None,
            },
            blocked,
        )
    }
}

impl Drop for Repos {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn audit_recognizes_blobs_anywhere_in_the_protected_history() {
    let f = Repos::new("trusted-range-objects");
    let protected = f.target.join("old-name.ftl");
    let translation = "test-message = Translation\n";
    fs::write(&protected, translation).unwrap();
    git(&f.target, &["add", "--", "old-name.ftl"]);
    git(
        &f.target,
        &["commit", "-qm", "Earlier protected translation"],
    );
    let blob = git(&f.target, &["rev-parse", "HEAD:old-name.ftl"]);
    git(&f.target, &["rm", "-q", "--", "old-name.ftl"]);
    git(
        &f.target,
        &["commit", "-qm", "Retire the protected filename"],
    );

    f.file("core/message.ftl", translation.as_bytes());
    let source = f.commit("Use the existing translation in a source commit");
    let history = f
        .build(&f.base, &source, None, &BTreeSet::new(), "owner/test")
        .unwrap();
    assert_eq!(
        git(
            &f.target,
            &["rev-parse", &format!("{}:core/message.ftl", history.tip)]
        ),
        blob
    );
}

#[test]
fn audit_rejects_an_unchecked_blob_that_only_another_local_branch_reaches() {
    let f = Repos::new("untrusted-local-objects");
    git(&f.target, &["switch", "-qc", "other"]);
    fs::write(f.target.join("local-file"), "unexamined local bytes\n").unwrap();
    git(&f.target, &["add", "--", "local-file"]);
    git(&f.target, &["commit", "-qm", "Unrelated local commit"]);
    let blob = git(&f.target, &["rev-parse", "HEAD:local-file"]);
    let other = git(&f.target, &["rev-parse", "HEAD"]);
    git(&f.target, &["switch", "-q", "master"]);
    let target = Git::new(&f.target, Role::Target);
    let donor = Git::new(&f.donor, Role::Donor);
    let trusted = trusted_objects(&target).unwrap();
    let excluded = BTreeSet::new();
    let unchecked = Catalogue::new(&donor, &target, &trusted, &excluded);
    assert!(unchecked.audit(&other).unwrap_err().contains(&blob));
}

#[test]
fn all_source_areas_and_merges_survive_every_run() {
    let f = Repos::new("all-trees");
    f.file("docs/guide.md", b"first revision\n");
    f.file("qt/aqt/feature.py", b"value = 7\n");
    f.file("trained/known.bin", b"\0inert test fixture");
    let first = f.commit(
        "First chapter\n\nCo-authored-by: Co Author <co@example.org>\nCo-authored-by: malformed",
    );
    let original_blob = git(&f.donor, &["rev-parse", "HEAD:trained/known.bin"]);
    let blocked = BTreeSet::from([original_blob.clone()]);
    let initial = f
        .build(&f.base, &first, None, &blocked, "owner/desktop")
        .unwrap();
    assert_eq!(
        (
            initial.previous.as_str(),
            initial.rewritten,
            initial.reused,
            initial.omitted
        ),
        (f.base.as_str(), 1, 1, 1)
    );
    assert!(!initial.already_merged);
    assert!(initial.credit_notes.contains("1 co-author"));
    let msg = git(
        &f.target,
        &["log", "-1", "--format=%an %ae %B", &initial.tip],
    );
    assert!(msg.contains("Original Author author@example.org First chapter"));
    assert!(msg.contains("Co-authored-by: Co Author <co@example.org>"));
    assert!(!msg.contains("malformed"));
    assert_eq!(
        git(
            &f.target,
            &["show", &format!("{}:docs/guide.md", initial.tip)]
        ),
        "first revision"
    );
    assert_eq!(
        git(
            &f.target,
            &["show", &format!("{}:qt/aqt/feature.py", initial.tip)]
        ),
        "value = 7"
    );
    assert_eq!(git(&f.target, &["rev-parse", "HEAD"]), f.base);
    let stored = Git::new(&f.target, Role::Target);
    assert!(
        !stored
            .output(&["cat-file", "-e", &original_blob], None)
            .unwrap()
            .status
            .success()
    );

    git(
        &f.target,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Accepted filtered history",
            &initial.tip,
        ],
    );
    git(&f.donor, &["checkout", "-qb", "some-side"]);
    f.file("pylib/library.py", b"side = 3\n");
    f.commit("Side feature");
    git(&f.donor, &["checkout", "-q", "master"]);
    fs::rename(
        f.donor.join("trained/known.bin"),
        f.donor.join("docs/renamed.txt"),
    )
    .unwrap();
    f.file("build.rs", b"fn main() {}\n");
    f.file("ts/application.ts", b"export const value = 2;\n");
    f.commit("Move files and add build and web changes");
    git(
        &f.donor,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Join the branches",
            "some-side",
        ],
    );
    let tip = git(&f.donor, &["rev-parse", "HEAD"]);
    let again = f
        .build(&first, &tip, Some(&initial.tip), &blocked, "owner/mobile")
        .unwrap();
    assert_eq!(again.previous, initial.tip);
    assert_eq!(again.omitted, 1);
    assert_eq!(
        git(&f.target, &["rev-parse", &format!("{}^1^1", again.tip)]),
        initial.tip
    );
    assert_eq!(
        git(&f.target, &["rev-parse", &format!("{}^2^1", again.tip)]),
        initial.tip
    );
    let paths = git(&f.target, &["ls-tree", "-r", "--name-only", &again.tip]);
    assert_eq!(
        paths,
        "build.rs\ndocs/guide.md\npylib/library.py\nqt/aqt/feature.py\nreadme\nts/application.ts"
    );
    let repeated = f
        .build(&first, &tip, Some(&initial.tip), &blocked, "owner/desktop")
        .unwrap();
    assert_eq!(repeated.tip, again.tip);
    let wrong = f.build(&first, &tip, Some(&f.base), &blocked, "owner/mobile");
    assert!(
        wrong
            .err()
            .unwrap()
            .contains("recorded filtered revision changed")
    );
    git(
        &f.target,
        &[
            "merge",
            "-q",
            "--no-ff",
            "-m",
            "Accept follow-up",
            &again.tip,
        ],
    );
    assert!(
        f.build(&tip, &tip, Some(&again.tip), &blocked, "owner/mobile")
            .unwrap()
            .already_merged
    );
    assert!(
        !stored
            .output(&["cat-file", "-e", &original_blob], None)
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn unseen_binary_in_a_deleted_historical_file_stops_publication() {
    let f = Repos::new("deleted-binary");
    f.file("docs/a normal name.md", b"bad\0bytes");
    f.commit("Old source change");
    let bad = git(&f.donor, &["rev-parse", "HEAD:docs/a normal name.md"]);
    fs::remove_file(f.donor.join("docs/a normal name.md")).unwrap();
    let tip = f.commit("Remove the old file");
    let err = f
        .build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
        .err()
        .unwrap();
    assert!(err.contains(&bad) && err.contains("a normal name.md"));
    let target = Git::new(&f.target, Role::Target);
    assert!(
        !target
            .output(&["cat-file", "-e", &bad], None)
            .unwrap()
            .status
            .success()
    );
    assert_eq!(git(&f.target, &["rev-parse", "HEAD"]), f.base);
    assert!(git(&f.target, &["status", "--porcelain"]).is_empty());
}

#[test]
fn a_previous_raw_mapping_never_bypasses_changed_exclusions() {
    use crate::checkpoint::HistoryCheckpoint;
    let f = Repos::new("durable-exclusion-change");
    f.file(
        "docs/known.txt",
        b"ordinary content used as an exclusion fixture\n",
    );
    let raw = f.commit("Proposed contents");
    let oid = git(&f.donor, &["rev-parse", "HEAD:docs/known.txt"]);
    let old = BTreeSet::from([oid]);
    let filtered = f
        .build(&f.base, &raw, None, &old, "owner/source")
        .unwrap()
        .tip;
    git(&f.target, &["merge", "--ff-only", &filtered]);
    let ck = HistoryCheckpoint {
        source: "owner/source".into(),
        filter: VERSION.into(),
        from: f.base.clone(),
        to: raw.clone(),
        base: f.base.clone(),
        previous_filtered: f.base.clone(),
        filtered: filtered.clone(),
    };
    let marker = f.target.join(HistoryCheckpoint::path(&ck.source));
    fs::create_dir_all(marker.parent().unwrap()).unwrap();
    fs::write(&marker, ck.json().unwrap()).unwrap();
    git(&f.target, &["add", "-A"]);
    git(
        &f.target,
        &["commit", "-qm", "Accept the first filtered checkpoint"],
    );
    assert!(
        f.build(&raw, &raw, Some(&filtered), &old, "owner/source")
            .unwrap()
            .already_merged
    );
    let err = f
        .build(
            &raw,
            &raw,
            Some(&filtered),
            &BTreeSet::new(),
            "owner/source",
        )
        .err()
        .unwrap();
    assert!(err.contains("recorded filtered revision changed"), "{err}");
    let err = f
        .build(&raw, &raw, None, &BTreeSet::new(), "owner/mobile")
        .err()
        .unwrap();
    assert!(err.contains("recorded filtered revision changed"), "{err}");
}

#[test]
fn a_manual_receipt_keeps_parent_identity_across_a_later_official_merge() {
    let f = Repos::new("durable-manual-receipt");
    f.file("docs/official.md", b"official\n");
    let upstream = f.commit("Next official Anki release");
    f.file("qt/addition.py", b"value = 7\n");
    let raw = f.commit("Scheduler adds a feature");
    let none = BTreeSet::new();
    let first = f.build(&f.base, &raw, None, &none, "owner/test").unwrap();
    git(&f.target, &["merge", "--ff-only", &first.tip]);
    git(
        &f.target,
        &["fetch", "-q", f.donor.to_str().unwrap(), &upstream],
    );
    git(
        &f.target,
        &[
            "merge",
            "--no-ff",
            "-qm",
            "Accept official Anki",
            "FETCH_HEAD",
        ],
    );
    let again = f
        .build(&raw, &raw, Some(&first.tip), &none, "owner/test")
        .unwrap();
    assert_eq!(again.tip, first.tip);
    assert!(again.already_merged);
}

#[test]
fn short_weight_json_and_unrecognized_model_files_are_refused() {
    let f = Repos::new("short-data");
    f.file(
        "notes/readme.txt",
        br#"{"weights":[0.175,0.12],"bias":[0.1]}"#,
    );
    let tip = f.commit("Source with short parameter data");
    assert!(
        f.build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
            .err()
            .unwrap()
            .contains("model data")
    );
    f.file("new-name.safetensors", b"looks like text");
    let tip = f.commit("New file");
    assert!(
        f.build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
            .err()
            .unwrap()
            .contains("unreviewed model")
    );
}

#[test]
fn unrelated_history_and_both_kinds_of_rewind_are_refused() {
    let f = Repos::new("rewind");
    f.file("normal.md", b"permitted source");
    let tip = f.commit("An update");
    let donor = Git::new(&f.donor, Role::Donor);
    let target = Git::new(&f.target, Role::Target);
    let policy = Filter {
        source: "owner/test",
        apply: Apply::Tree,
        github: None,
    };
    assert!(
        filter(&donor, &target, &tip, &f.base, None, &policy)
            .err()
            .unwrap()
            .contains("no longer descends")
    );
    assert!(
        filter(&donor, &donor, &f.base, &tip, None, &policy)
            .err()
            .unwrap()
            .contains("separate object")
    );
    git(&f.donor, &["checkout", "-q", "--orphan", "new-history"]);
    f.file("another", b"orphan");
    let other = f.commit("Unrelated root");
    assert!(
        filter(&donor, &target, &other, &other, None, &policy)
            .err()
            .unwrap()
            .contains("common history")
    );
}

#[test]
fn executable_links_and_submodule_entries_keep_their_modes() {
    let f = Repos::new("file-kinds");
    f.file("scripts/study", b"#!/bin/sh\nexit 0\n");
    f.file("path text", b"scripts/study");
    git(&f.donor, &["add", "--", "path text", "scripts/study"]);
    git(&f.donor, &["update-index", "--chmod=+x", "scripts/study"]);
    let link = git(&f.donor, &["hash-object", "-w", "path text"]);
    git(
        &f.donor,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link},current"),
        ],
    );
    git(
        &f.donor,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{},external", f.base),
        ],
    );
    git(&f.donor, &["commit", "-qm", "Preserve distinct file modes"]);
    let tip = git(&f.donor, &["rev-parse", "HEAD"]);
    let result = f
        .build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
        .unwrap();
    assert_eq!(
        git(&f.donor, &["ls-tree", "-r", &tip]),
        git(&f.target, &["ls-tree", "-r", &result.tip])
    );
}

#[test]
fn target_linked_to_unfiltered_objects_is_ineligible() {
    let f = Repos::new("linked-target");
    let path = f.root.join("linked");
    git(&f.root, &["clone", "-q", "--shared", "donor", "linked"]);
    let donor = Git::new(&f.donor, Role::Donor);
    let linked = Git::new(&path, Role::Target);
    let policy = Filter {
        source: "owner/test",
        apply: Apply::Tree,
        github: None,
    };
    assert!(
        filter(&donor, &linked, &f.base, &f.base, None, &policy)
            .err()
            .unwrap()
            .contains("alternates")
    );
}

#[test]
fn local_commit_settings_do_not_change_filtered_ids() {
    let f = Repos::new("commit-settings");
    f.file("docs/é.md", "utf-8 content".as_bytes());
    let tip = f.commit("Preserve accented words");
    let first = f
        .build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
        .unwrap();
    git(&f.target, &["config", "i18n.commitEncoding", "ISO-8859-1"]);
    git(&f.target, &["config", "commit.gpgSign", "true"]);
    let next = f
        .build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
        .unwrap();
    assert_eq!(first.tip, next.tip);
}

#[test]
fn partial_donor_requires_classification_before_copying_text() {
    let f = Repos::new("remote-classification");
    f.file("docs/new.md", b"new source text");
    let tip = f.commit("A new file");
    let blob = git(&f.donor, &["rev-parse", "HEAD:docs/new.md"]);
    git(&f.donor, &["config", "remote.source.promisor", "true"]);
    let err = f
        .build(&f.base, &tip, None, &BTreeSet::new(), "owner/test")
        .err()
        .unwrap();
    assert!(err.contains("requires a remote content classification"));
    let target = Git::new(&f.target, Role::Target);
    assert!(
        !target
            .output(&["cat-file", "-e", &blob], None)
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn reading_merge_authors_never_requires_parent_file_contents() {
    let f = Repos::new("merge-credit");
    let upstream_blob = git(&f.donor, &["rev-parse", "HEAD:readme"]);
    git(&f.donor, &["checkout", "-qb", "side"]);
    fs::rename(f.donor.join("readme"), f.donor.join("from-side")).unwrap();
    let side = f.commit("Rename upstream text");
    git(&f.donor, &["checkout", "-q", "master"]);
    f.file("readme", b"first parent\n");
    let first = f.commit("Update upstream text");
    f.file("readme", b"merge result\n");
    git(&f.donor, &["add", "--", "readme"]);
    let tree = git(&f.donor, &["write-tree"]);
    let merge = git(
        &f.donor,
        &[
            "commit-tree",
            &tree,
            "-p",
            &first,
            "-p",
            &side,
            "-m",
            "Credit both lines",
        ],
    );
    // The target already owns this upstream blob. A filtered donor can have
    // only its tree entry, just like a donor lacking an excluded payload.
    fs::remove_file(
        f.donor
            .join(".git/objects")
            .join(&upstream_blob[..2])
            .join(&upstream_blob[2..]),
    )
    .unwrap();
    let built = f
        .build(&f.base, &merge, None, &BTreeSet::new(), "owner/test")
        .unwrap();
    assert_eq!(
        git(&f.target, &["show", "-s", "--format=%s", &built.tip]),
        "Credit both lines"
    );
    assert_eq!(
        git(&f.target, &["show", &format!("{}:readme", built.tip)]),
        "merge result"
    );
}
