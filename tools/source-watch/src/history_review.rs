// SPDX-License-Identifier: AGPL-3.0-or-later

//! Build a review branch from verified filtered objects. No checkout or index is touched.

use crate::checkpoint::HistoryCheckpoint;
use crate::source_port::{self, Filter, Proposal, history};
use crate::workflow_review;
use crate::workspace::Git;

pub(crate) struct Revision<'a> {
    /// The saved proposal base on recovery. It may precede the current protected head.
    pub base: &'a str,
    pub protected: &'a str,
    pub from: &'a str,
    pub tip: &'a str,
    pub previous_filtered: Option<&'a str>,
}

pub(crate) struct HistoryProposal {
    pub branch: Proposal,
    pub workflows: Option<workflow_review::WorkflowChange>,
}

pub(crate) fn prepare(
    donor: &Git<'_>,
    target: &Git<'_>,
    revision: &Revision<'_>,
    filter: &Filter<'_>,
) -> Result<HistoryProposal, String> {
    source_port::validate(filter.source, revision.from, revision.tip)?;
    let base = revision.base;
    if !source_port::revision(base)
        || !source_port::revision(revision.protected)
        || target.value(&["rev-parse", "HEAD"])? != base
    {
        return Err("target checkout differs from the verified default branch".into());
    }
    let history = history::filter(
        donor,
        target,
        revision.from,
        revision.tip,
        revision.previous_filtered,
        filter,
    )?;
    // Only the watcher writes accepted and pending records. Check the source
    // side so ordinary metadata updates already on the target remain intact.
    let ancestors = target.value(&["merge-base", "--all", base, &history.tip])?;
    for ancestor in ancestors.lines() {
        let changed = target.output(
            &[
                "diff",
                "--quiet",
                "--no-ext-diff",
                "--no-textconv",
                ancestor,
                &history.tip,
                "--",
                ".ankiquest/source-ports",
            ],
            None,
        )?;
        match changed.status.code() {
            Some(0) => (),
            Some(1) => {
                return Err(
                    "the source changes watcher-owned metadata; review that change separately"
                        .into(),
                );
            }
            _ => {
                return Err(
                    "Git could not verify the source's changes to watcher-owned metadata".into(),
                );
            }
        }
    }
    let checkpoint = HistoryCheckpoint {
        source: filter.source.into(),
        filter: history::VERSION.into(),
        from: revision.from.into(),
        to: revision.tip.into(),
        base: base.into(),
        previous_filtered: history.previous,
        filtered: history.tip,
    };
    let date = target.value(&["show", "-s", "--format=%cI", &checkpoint.filtered])?;
    let (tree, parents, instructions) = if history.already_merged {
        (
            target.value(&["rev-parse", &format!("{base}^{{tree}}")])?,
            vec![base.to_owned()],
            String::from(
                "The filtered source is already reachable from the default branch. This draft records its reviewed revision.",
            ),
        )
    } else {
        let out = target.output(
            &[
                "merge-tree",
                "--write-tree",
                "--name-only",
                "-z",
                base,
                &checkpoint.filtered,
            ],
            None,
        )?;
        let mut fields = out.stdout.split(|byte| *byte == 0);
        let raw_tree = fields.next().unwrap_or_default();
        let tree = std::str::from_utf8(raw_tree)
            .map_err(|_| "invalid merge tree")?
            .trim();
        if !matches!(out.status.code(), Some(0 | 1)) || !source_port::revision(tree) {
            return Err("Git could not compute the merge tree with the protected target".into());
        }
        if out.status.success() {
            (
                tree.into(),
                vec![base.to_owned(), checkpoint.filtered.clone()],
                String::from(
                    "Git merged the filtered source with the default branch cleanly. Review that integration and retain both parents.",
                ),
            )
        } else {
            (
                target.value(&["rev-parse", &format!("{}^{{tree}}", checkpoint.filtered)])?,
                vec![checkpoint.filtered.clone()],
                conflict_report(fields.take_while(|path| !path.is_empty())),
            )
        }
    };
    let path = HistoryCheckpoint::path(filter.source);
    let data = checkpoint.json()?;
    let blob = target.bytes(&["hash-object", "-w", "--stdin"], Some(data.as_bytes()))?;
    let blob = std::str::from_utf8(&blob)
        .map_err(|_| "invalid checkpoint blob")?
        .trim();
    if !source_port::revision(blob) {
        return Err("Git returned an invalid checkpoint blob".into());
    }
    let tree = tree_with_file(target, Some(&tree), &path, blob)?;
    let message = format!(
        "chore(sync): review filtered history of {}\n\nFiltered-source-tip: {}\n",
        filter.source, checkpoint.to
    );
    let head = target.commit_tree(&tree, &parents, &message, None, &date)?;
    let mut body = format!(
        "Review the complete eligible source trees from [`{source}`](https://github.com/{source}/commit/{tip}).\n\n\
         {instructions}\n\n\
         Filtered source tip: `{filtered}`  \nProtected target: `{base}`  \nFilter version: `{version}`\n\n\
         Rewrote {rewritten} commits, reused {reused} trusted history frontiers and omitted {omitted} distinct excluded blobs.\n\n\
         {}Use **Create a merge commit** after review and passing checks. The next update verifies that the accepted filtered tip is reachable from the protected target. Squashing or rebasing the branch loses that ancestry.\n\n\
         Opened by AnkiQuest/AnkiQuest-Sync.",
        history.credit_notes,
        source = checkpoint.source,
        tip = checkpoint.to,
        filtered = checkpoint.filtered,
        version = checkpoint.filter,
        rewritten = history.rewritten,
        reused = history.reused,
        omitted = history.omitted,
    );
    // A recovered branch keeps its original head. Review the workflows it would
    // publish against what the destination trusts today.
    let workflows = workflow_review::compare(target, revision.protected, &head)?;
    if let Some(change) = &workflows {
        body.push_str(&format!(
            "\n\nThe proposed branch changes these GitHub workflows compared with `{}`.\n\n{}",
            revision.protected,
            workflow_details(change)
        ));
    }
    Ok(HistoryProposal {
        branch: Proposal { head, body },
        workflows,
    })
}

pub(crate) fn workflow_details(change: &workflow_review::WorkflowChange) -> String {
    let (_, paths) = display_paths(change.paths.iter().map(Vec::as_slice));
    format!(
        "Target workflows `{}`  \nProposed workflows `{}`\n{}",
        change.base, change.proposed, paths
    )
}

/// Display the name list that precedes Git's own commentary without allowing
/// unusual repository filenames to turn into Markdown or reviewer mentions.
fn display_paths<'a>(paths: impl Iterator<Item = &'a [u8]>) -> (usize, String) {
    use std::fmt::Write;
    let mut list = String::new();
    let mut count = 0;
    for path in paths {
        count += 1;
        if count > 25 {
            continue;
        }
        list.push_str("\n- `");
        for &byte in path.iter().take(180) {
            if byte.is_ascii_alphanumeric() || b"/_.- ".contains(&byte) {
                list.push(char::from(byte));
            } else {
                write!(list, "\\x{byte:02x}").expect("writing to a String");
            }
        }
        if path.len() > 180 {
            list.push_str("...");
        }
        list.push('`');
    }
    if count > 25 {
        write!(list, "\n- {} more paths", count - 25).expect("writing to a String");
    }
    (count, list)
}

fn conflict_report<'a>(paths: impl Iterator<Item = &'a [u8]>) -> String {
    let (count, list) = display_paths(paths);
    format!(
        "Git found merge conflicts. This branch carries the filtered source side. \
             Resolve the conflicts with the target branch, review the result and retain the filtered commit as an ancestor.\n\n\
             Conflicted paths ({count})\n{list}"
    )
}

/// Replace one regular file, writing only the trees on its path. Keep raw Git
/// names everywhere else, including names outside UTF-8.
fn tree_with_file(
    target: &Git<'_>,
    tree: Option<&str>,
    path: &str,
    blob: &str,
) -> Result<String, String> {
    let (name, rest) = path
        .split_once('/')
        .map_or((path, None), |(n, r)| (n, Some(r)));
    let source = match tree {
        Some(tree) => target.bytes(&["ls-tree", "-z", tree], None)?,
        None => Vec::new(),
    };
    let mut entries = Vec::new();
    let mut child = None;
    for row in source
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let tab = row
            .iter()
            .position(|byte| *byte == b'\t')
            .ok_or("invalid checkpoint tree entry")?;
        if &row[tab + 1..] != name.as_bytes() {
            entries.extend_from_slice(row);
            entries.push(0);
            continue;
        }
        let header =
            std::str::from_utf8(&row[..tab]).map_err(|_| "invalid checkpoint tree header")?;
        let prefix = if rest.is_some() {
            "040000 tree "
        } else {
            "100644 blob "
        };
        let oid = header
            .strip_prefix(prefix)
            .filter(|oid| source_port::revision(oid))
            .ok_or("checkpoint path is occupied by a different kind of Git object")?;
        child = Some(oid);
    }
    let entry = if let Some(rest) = rest {
        format!(
            "040000 tree {}\t{name}\0",
            tree_with_file(target, child, rest, blob)?
        )
    } else {
        format!("100644 blob {blob}\t{name}\0")
    };
    entries.extend_from_slice(entry.as_bytes());
    let oid = target.bytes(&["mktree", "-z"], Some(&entries))?;
    let oid = std::str::from_utf8(&oid)
        .map_err(|_| "invalid checkpoint tree")?
        .trim();
    if !source_port::revision(oid) {
        return Err("Git returned an invalid checkpoint tree".into());
    }
    Ok(oid.into())
}
