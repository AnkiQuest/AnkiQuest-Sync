// SPDX-License-Identifier: AGPL-3.0-or-later

//! Compare the workflow files on the effective review branch with the target.

use crate::source_port::revision;
use crate::workspace::Git;

const DIRECTORY: &str = ".github/workflows";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WorkflowChange {
    pub base: String,
    pub proposed: String,
    pub paths: Vec<Vec<u8>>,
}

fn workflow_tree(repo: &Git<'_>, rev: &str) -> Result<String, String> {
    let raw = repo.bytes(&["ls-tree", "-z", rev, "--", DIRECTORY], None)?;
    if raw.is_empty() {
        return Ok("absent".into());
    }
    let entry = std::str::from_utf8(&raw).map_err(|_| "invalid workflow directory entry")?;
    let (meta, path) = entry
        .split_once('\t')
        .ok_or("missing workflow directory name")?;
    let oid = meta
        .split_ascii_whitespace()
        .last()
        .ok_or("missing workflow tree ID")?;
    if path.strip_suffix('\0') != Some(DIRECTORY) || !revision(oid) {
        return Err("invalid workflow directory".into());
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
            DIRECTORY,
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
