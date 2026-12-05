// SPDX-License-Identifier: AGPL-3.0-or-later

//! Rebuild complete fork trees without fetching donor objects into the repository that pushes.

mod accepted;
#[cfg(test)]
mod tests;
mod trees;

use std::collections::{BTreeMap, BTreeSet};

use super::{Author, DroppedCredits, Filter, revision, validate};
use crate::workspace::Git;
use trees::Catalogue;

/// This identifies the rules that produce the permanent, filtered commit IDs.
pub(crate) const VERSION: &str = "full-tree-v1";
const CHANGED: &str =
    "the recorded filtered revision changed; review the filter migration before merging";

pub(crate) struct History {
    pub tip: String,
    pub previous: String,
    pub rewritten: usize,
    pub reused: usize,
    pub omitted: usize,
    pub credit_notes: String,
    pub already_merged: bool,
}

struct Commit {
    id: String,
    tree: String,
    parents: Vec<String>,
}

/// Keep the graph in parent-first order. Stop at original commits already in
/// the trusted target; rewriting those would duplicate Anki's upstream history.
fn source_graph(
    donor: &Git<'_>,
    tip: &str,
    from: &str,
    trusted: &BTreeSet<String>,
    accepted: &BTreeMap<String, String>,
) -> Result<(Vec<Commit>, BTreeSet<String>), String> {
    let rows = donor.value(&[
        "log",
        "--no-show-signature",
        "--topo-order",
        "--format=%H %T %P",
        tip,
        "--",
    ])?;
    let mut needed = BTreeSet::from([tip.to_owned()]);
    // A genuinely new official ancestor can cut off the older source revision
    // in the tip's walk. Rebuild its accepted identity independently.
    if accepted.contains_key(from) || !trusted.contains(from) {
        needed.insert(from.to_owned());
    }
    let mut frontier = BTreeSet::new();
    let mut commits = Vec::new();
    for row in rows.lines() {
        let mut fields = row.split_ascii_whitespace();
        let id = fields.next().ok_or("missing source commit")?;
        if !needed.remove(id) {
            continue;
        }
        if trusted.contains(id) && !accepted.contains_key(id) {
            frontier.insert(id.to_owned());
            continue;
        }
        let tree = fields.next().ok_or("missing source tree")?;
        let parents: Vec<_> = fields.map(str::to_owned).collect();
        if !revision(id) || !revision(tree) || parents.iter().any(|id| !revision(id)) {
            return Err("invalid source graph".into());
        }
        needed.extend(parents.iter().cloned());
        commits.push(Commit {
            id: id.into(),
            tree: tree.into(),
            parents,
        });
    }
    if !needed.is_empty() || frontier.is_empty() {
        return Err(
            "the fork has no verified common history with the target; check the full clones".into(),
        );
    }
    commits.reverse();
    Ok((commits, frontier))
}

fn ancestor(repo: &Git<'_>, before: &str, after: &str) -> Result<bool, String> {
    let result = repo.output(&["merge-base", "--is-ancestor", before, after], None)?;
    match result.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err("Git could not check the commit ancestry".into()),
    }
}

fn trusted_objects(target: &Git<'_>) -> Result<BTreeSet<String>, String> {
    if target.value(&["rev-parse", "--is-shallow-repository"])? != "false" {
        return Err("the trusted target needs its full commit history".into());
    }
    let objects = target.value(&["rev-list", "--objects", "--no-object-names", "HEAD"])?;
    Ok(objects.lines().map(str::to_owned).collect())
}

/// Never let a malformed manifest turn into an empty or permissive policy.
fn exclusions() -> Result<BTreeSet<String>, String> {
    let mut set = BTreeSet::new();
    for line in include_str!("omitted-v1.txt").lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if !revision(line) || !set.insert(line.to_owned()) {
            return Err("invalid or duplicate filtered-history exclusion".into());
        }
    }
    if set.is_empty() {
        return Err("the reviewed filtered-history exclusions are missing".into());
    }
    Ok(set)
}

/// The caller checks out the trusted destination base before calling this.
/// Only verified blobs, reconstructed trees and attributed commits are written.
/// HEAD, the index, the worktree and every remote ref stay untouched.
pub(crate) fn filter(
    donor: &Git<'_>,
    target: &Git<'_>,
    from: &str,
    tip: &str,
    previous_filtered: Option<&str>,
    filter: &Filter<'_>,
) -> Result<History, String> {
    validate(filter.source, from, tip)?;
    let common = ["rev-parse", "--path-format=absolute", "--git-common-dir"];
    if donor.value(&common)? == target.value(&common)? {
        return Err("the donor and target must use separate object databases".into());
    }
    if target
        .value(&["count-objects", "-v"])?
        .lines()
        .any(|line| line.starts_with("alternate: "))
    {
        return Err("the publishing repository must own its objects without alternates".into());
    }
    if donor.value(&["rev-parse", "--is-shallow-repository"])? != "false" {
        return Err("the donor needs its full commit history".into());
    }
    if !ancestor(donor, from, tip)? {
        return Err("source no longer descends from the recorded revision".into());
    }
    rebuild(
        donor,
        target,
        from,
        tip,
        previous_filtered,
        filter,
        &exclusions()?,
    )
}

fn rebuild(
    donor: &Git<'_>,
    target: &Git<'_>,
    from: &str,
    tip: &str,
    previous_filtered: Option<&str>,
    filter: &Filter<'_>,
    exclusions: &BTreeSet<String>,
) -> Result<History, String> {
    let trusted = trusted_objects(target)?;
    if let Some(id) = trusted.intersection(exclusions).next() {
        return Err(format!(
            "excluded object {id} is already reachable in the trusted target"
        ));
    }
    let mut accepted = accepted::checkpoints(target)?;
    if let Some(previous) = previous_filtered {
        accepted::prior(donor, target, from, previous, &mut accepted, &trusted)?;
    }
    let (commits, frontier) = source_graph(donor, tip, from, &trusted, &accepted)?;
    let mut catalogue = Catalogue::new(donor, target, &trusted, exclusions);
    for commit in &commits {
        catalogue.inspect(&commit.tree, b"")?;
    }
    catalogue.copy_blobs(filter)?;

    let mut mapped = BTreeMap::new();
    let mut dropped = DroppedCredits::default();
    for commit in &commits {
        let tree = catalogue.write_tree(&commit.tree)?;
        let parents: Vec<_> = commit
            .parents
            .iter()
            .map(|id| {
                mapped
                    .get(id)
                    .cloned()
                    .or_else(|| frontier.get(id).cloned())
                    .ok_or("unmapped source parent")
            })
            .collect::<Result<_, _>>()?;
        let writer = Author::read(donor, &commit.id, &mut dropped)?;
        // Two forks sharing a commit must share its filtered ID. The filter
        // version belongs in the checkpoint, so a rule change rewrites only
        // the first affected tree and its descendants.
        let message = format!(
            "{}\n\nFiltered-from: {}\n{}",
            writer.subject, commit.id, writer.coauthors
        );
        let id = target.commit_tree(
            &tree,
            &parents,
            &message,
            Some((&writer.name, &writer.email)),
            &writer.date,
        )?;
        if accepted
            .get(&commit.id)
            .is_some_and(|expected| expected != &id)
        {
            return Err(CHANGED.into());
        }
        mapped.insert(commit.id.clone(), id);
    }
    let resolve = |id: &str| {
        mapped
            .get(id)
            .or_else(|| trusted.get(id))
            .cloned()
            .ok_or_else(|| format!("unmapped source revision {id}"))
    };
    let previous = resolve(from)?;
    if previous_filtered.is_some_and(|expected| expected != previous) {
        return Err(CHANGED.into());
    }
    let head = resolve(tip)?;
    catalogue.audit(&head)?;
    let mut credit_notes = String::new();
    dropped.describe(&mut credit_notes, filter.source);
    Ok(History {
        already_merged: ancestor(target, &head, "HEAD")?,
        tip: head,
        previous,
        rewritten: commits.len(),
        reused: frontier.len(),
        omitted: catalogue.omitted.len(),
        credit_notes,
    })
}
