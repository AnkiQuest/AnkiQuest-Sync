// SPDX-License-Identifier: AGPL-3.0-or-later

//! Recover the raw IDs the protected target has previously accepted as rewrites.

use super::{BTreeMap, BTreeSet, Git, ancestor, revision};
use crate::checkpoint::HistoryCheckpoint;

const DIRECTORY: &str = ".ankiquest/source-ports/history/";
type Mappings = BTreeMap<String, String>;

fn changed() -> String {
    super::CHANGED.into()
}

fn record(known: &mut Mappings, raw: &str, filtered: &str) -> Result<(), String> {
    if !revision(raw) || !revision(filtered) || known.get(raw).is_some_and(|id| id != filtered) {
        return Err(changed());
    }
    known.insert(raw.to_owned(), filtered.to_owned());
    Ok(())
}

fn check_tip(
    target: &Git<'_>,
    known: &mut Mappings,
    raw: &str,
    filtered: &str,
) -> Result<(), String> {
    if raw == filtered {
        return Ok(());
    }
    let attribution = target.watcher_log(
        &format!("{filtered}^!"),
        "Filtered-from:",
        "%H%x09%(trailers:key=Filtered-from,valueonly,separator=%x2c)",
    )?;
    if attribution != format!("{filtered}\t{raw}") {
        return Err("protected checkpoint has the wrong source revision".into());
    }
    record(known, raw, filtered)
}

/// Read only the protected checkpoint tree. For each accepted integration the
/// old base excludes both its ordinary upstream history and unrelated target
/// commits. Follow older checkpoints so a later official sync cannot erase
/// an earlier raw-to-filtered identity.
pub(super) fn checkpoints(target: &Git<'_>) -> Result<Mappings, String> {
    let rows = target.value(&["ls-tree", "-r", "--name-only", "HEAD", "--", DIRECTORY])?;
    let mut known = Mappings::new();
    for path in rows.lines() {
        let source = path
            .strip_prefix(DIRECTORY)
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|name| super::super::repo_name(name))
            .ok_or("invalid protected history checkpoint path")?;
        let mut at = String::from("HEAD");
        let mut next_baseline = None;
        loop {
            let entry = target.value(&[
                "ls-tree",
                "--format=%(objectmode) %(objectname)",
                &at,
                "--",
                path,
            ])?;
            if entry.is_empty() {
                break;
            }
            let oid = entry
                .strip_prefix("100644 ")
                .filter(|id| revision(id))
                .ok_or("protected history checkpoint is not a regular Git blob")?;
            let ck = HistoryCheckpoint::read(source, &target.value(&["cat-file", "blob", oid])?)?;
            if next_baseline
                .as_ref()
                .is_some_and(|(raw, filtered)| raw != &ck.to || filtered != &ck.filtered)
            {
                return Err("the accepted checkpoint chain has a different baseline".into());
            }
            if ck.base == at
                || !ancestor(target, &ck.base, &at)?
                || !ancestor(target, &ck.filtered, &at)?
                || !ancestor(target, &ck.previous_filtered, &at)?
            {
                return Err(
                    "protected checkpoint history is not reachable at its accepted revision".into(),
                );
            }
            // Only filter-generated commits belong to this range. Their
            // claims are checked against the actual reconstructed donor IDs.
            let range = format!("{}..{}", ck.base, ck.filtered);
            let rows = target.watcher_log(
                &range,
                "Filtered-from:",
                "%H%x09%(trailers:key=Filtered-from,valueonly,separator=%x2c)",
            )?;
            let count = target.value(&["rev-list", "--count", &range])?;
            if count.parse::<usize>().ok() != Some(rows.lines().count()) {
                return Err("unexpected commit in an accepted filtered range".into());
            }
            for row in rows.lines() {
                let (id, original) = row
                    .split_once('\t')
                    .ok_or("missing protected source attribution")?;
                record(&mut known, original, id)?;
            }
            check_tip(target, &mut known, &ck.to, &ck.filtered)?;
            check_tip(target, &mut known, &ck.from, &ck.previous_filtered)?;
            next_baseline = Some((ck.from, ck.previous_filtered));
            at = ck.base;
        }
    }
    Ok(known)
}

/// A manual preview can name a verified prior tip even on a checkout without
/// its checkpoint file. Walk its real donor and filtered parents in parallel.
/// A matching trailer alone never establishes this mapping.
pub(super) fn prior(
    donor: &Git<'_>,
    target: &Git<'_>,
    raw: &str,
    filtered: &str,
    known: &mut Mappings,
    trusted: &BTreeSet<String>,
) -> Result<(), String> {
    if known.get(raw).is_some_and(|id| id == filtered) || raw == filtered {
        return Ok(());
    }
    if !revision(filtered) || !trusted.contains(filtered) {
        return Err(changed());
    }
    let rows = donor.value(&["log", "--no-show-signature", "--format=%H %P", raw, "--"])?;
    let parents: BTreeMap<_, _> = rows
        .lines()
        .map(|row| row.split_once(' ').unwrap_or((row, "")))
        .collect();
    let rewritten = target.value(&[
        "log",
        "--no-show-signature",
        "--format=%H %P%x09%(trailers:key=Filtered-from,valueonly,separator=%x2c)",
        filtered,
        "--",
    ])?;
    let filtered_rows: BTreeMap<_, _> = rewritten
        .lines()
        .filter_map(|row| {
            let (commit, original) = row.split_once('\t')?;
            let (id, previous) = commit.split_once(' ')?;
            Some((id, (original.trim(), previous)))
        })
        .collect();
    let mut pending = vec![(raw, filtered)];
    let mut visited = BTreeSet::new();
    while let Some((raw, filtered)) = pending.pop() {
        if raw == filtered || !visited.insert((raw, filtered)) {
            continue;
        }
        let (original, filtered_parents) = filtered_rows.get(filtered).ok_or_else(changed)?;
        if *original != raw {
            return Err(changed());
        }
        record(known, raw, filtered)?;
        let originals = parents
            .get(raw)
            .ok_or_else(changed)?
            .split_ascii_whitespace();
        let equivalents = filtered_parents.split_ascii_whitespace();
        if originals.clone().count() != equivalents.clone().count() {
            return Err(changed());
        }
        pending.extend(originals.zip(equivalents));
    }
    Ok(())
}
