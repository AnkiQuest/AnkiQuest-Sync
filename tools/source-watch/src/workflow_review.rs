// SPDX-License-Identifier: AGPL-3.0-or-later

//! Compare the held paths (`.github` and `.gitmodules`) on the effective
//! review branch with the target.

use crate::github::GitHub;
use crate::source_port::revision;
use crate::watched::Entry;
use crate::workspace::Git;
use serde::{Deserialize, Serialize};

// Workflows run the local actions and scripts beside them, so the whole
// directory is reviewed. CI checks out the submodules `.gitmodules` names,
// so a changed submodule URL is held too.
const HELD: [&str; 2] = [".github", ".gitmodules"];
const ABSENT: &str = "absent";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WorkflowChange {
    pub base: String,
    pub proposed: String,
    pub paths: Vec<Vec<u8>>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Review {
    source: String,
    target: String,
    base: String,
    proposed: String,
}

impl Review {
    pub(crate) fn new(entry: &Entry, change: &WorkflowChange) -> Self {
        Self {
            source: entry.source.clone(),
            target: entry.target.clone(),
            base: change.base.clone(),
            proposed: change.proposed.clone(),
        }
    }

    pub(crate) fn path(&self) -> String {
        format!("workflow-reviews/{}/{}.json", self.target, self.source)
    }

    pub(crate) fn json(&self) -> String {
        serde_json::to_string(self).expect("a record contains only strings")
    }

    fn matches(&self, json: Option<&str>) -> bool {
        json.and_then(|json| serde_json::from_str::<Self>(json).ok())
            .as_ref()
            == Some(self)
    }

    pub(crate) fn approved(
        &self,
        gh: &impl GitHub,
        repo: &str,
        branch: &str,
    ) -> Result<bool, String> {
        let tip = gh.commit(repo, branch)?;
        if !revision(&tip) {
            return Err("invalid Sync default branch revision".into());
        }
        let path = self.path();
        let matches = |rev: &str| -> Result<bool, String> {
            Ok(self.matches(gh.optional_file(repo, &path, rev)?.as_deref()))
        };
        if !matches(&tip)? {
            return Ok(false);
        }

        // A merged PR must have introduced this record, and its reviewed head
        // must contain the same decision as the current default branch.
        for pull in gh.file_pulls(repo, &tip, &path)? {
            if let Some((head, before_merge)) = pull.approved(repo, branch)
                && matches(head)?
                && !matches(before_merge)?
            {
                if gh.commit(repo, branch)? != tip {
                    return Err("Sync's workflow review changed during verification; retry".into());
                }
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Deserialize)]
struct Actor {
    login: String,
    #[serde(rename = "__typename")]
    kind: String,
}

#[derive(Clone, Deserialize)]
struct Object {
    oid: String,
}

#[derive(Clone, Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Clone, Deserialize)]
struct Merge {
    parents: Nodes<Object>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    name_with_owner: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    has_next_page: bool,
}

#[derive(Clone, Deserialize)]
struct Opinion {
    author: Option<Actor>,
    state: String,
    commit: Option<Object>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Opinions {
    nodes: Vec<Opinion>,
    page_info: Page,
}

/// GitHub returns only the latest opinion from each reviewer with write access.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReviewedPull {
    repository: Repository,
    base_ref_name: String,
    head_ref_oid: String,
    merged: bool,
    author: Option<Actor>,
    merge_commit: Option<Merge>,
    latest_opinionated_reviews: Opinions,
}

impl ReviewedPull {
    fn approved(&self, repo: &str, branch: &str) -> Option<(&str, &str)> {
        let reviews = &self.latest_opinionated_reviews;
        if !self.merged
            || !self.repository.name_with_owner.eq_ignore_ascii_case(repo)
            || self.base_ref_name != branch
            || !revision(&self.head_ref_oid)
            || reviews.page_info.has_next_page
            || reviews.nodes.iter().any(|r| r.state == "CHANGES_REQUESTED")
        {
            return None;
        }
        let author = &self.author.as_ref()?.login;
        let parent = &self.merge_commit.as_ref()?.parents.nodes.first()?.oid;
        let approved = reviews.nodes.iter().any(|r| {
            r.state == "APPROVED"
                && r.author
                    .as_ref()
                    .is_some_and(|a| a.kind == "User" && !a.login.eq_ignore_ascii_case(author))
                && r.commit
                    .as_ref()
                    .is_some_and(|c| c.oid == self.head_ref_oid)
        });
        (revision(parent) && approved).then_some((self.head_ref_oid.as_str(), parent.as_str()))
    }
}

/// The held paths as one ID: a tree of just their root entries, so a change
/// to either changes it. A reviewer rebuilds it with
/// `git ls-tree <rev> -- .github .gitmodules | git mktree`.
fn workflow_tree(repo: &Git<'_>, rev: &str) -> Result<String, String> {
    let mut args = vec!["ls-tree", "-z", rev, "--"];
    args.extend(HELD);
    let raw = repo.bytes(&args, None)?;
    if raw.is_empty() {
        return Ok(ABSENT.into());
    }
    for entry in raw.split(|b| *b == 0).filter(|entry| !entry.is_empty()) {
        let entry = std::str::from_utf8(entry).map_err(|_| "invalid held path entry")?;
        let (meta, path) = entry.split_once('\t').ok_or("missing held path name")?;
        let oid = meta
            .split_ascii_whitespace()
            .last()
            .ok_or("missing held path ID")?;
        if !HELD.contains(&path) || !revision(oid) {
            return Err("invalid held path".into());
        }
    }
    let out = repo.bytes(&["mktree", "-z"], Some(&raw))?;
    let oid = String::from_utf8(out).map_err(|_| "invalid held tree ID")?;
    let oid = oid.trim();
    if !revision(oid) {
        return Err("invalid held tree ID".into());
    }
    Ok(oid.into())
}

pub(crate) fn compare(
    repo: &Git<'_>,
    base: &str,
    head: &str,
) -> Result<Option<WorkflowChange>, String> {
    let before = workflow_tree(repo, base)?;
    let after = workflow_tree(repo, head)?;
    if before == after {
        return Ok(None);
    }
    let raw = repo.bytes(
        &[
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--name-only",
            "-z",
            base,
            head,
            "--",
            HELD[0],
            HELD[1],
        ],
        None,
    )?;
    let paths = raw
        .split(|b| *b == 0)
        .filter(|path| !path.is_empty())
        .map(<[u8]>::to_vec)
        .collect();
    Ok(Some(WorkflowChange {
        base: before,
        proposed: after,
        paths,
    }))
}
