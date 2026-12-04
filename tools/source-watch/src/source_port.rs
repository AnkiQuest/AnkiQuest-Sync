// SPDX-License-Identifier: AGPL-3.0-or-later

//! Source ports use two object databases. Only selected, checked text patches
//! cross into the target index. Every replayed commit descends from target history.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::checkpoint::Checkpoint;
use crate::github::GitHub;
use crate::watched::Apply;
use crate::workspace::Git;

#[path = "history/mod.rs"]
pub(crate) mod history;

const MAX_SOURCE_BYTES: usize = 256 * 1024;
const MAX_ENGINE_BYTES: usize = 640 * 1024;
const MAX_QT_SCHEDULER_BYTES: usize = 1152 * 1024;
const MAX_DRAFT_BYTES: usize = 1024 * 1024;
const MAX_REVIEW_BYTES: usize = 8 * 1024 * 1024;
const MAX_ENCODED_RUN: usize = 450;
// A wrapped line of encoded data: MIME base64 uses 76 characters.
const MIN_ENCODED_LINE: usize = 32;
// An unprefixed hex word as long as an f32 bit pattern counts as a number.
const MIN_HEX_WORD: usize = 8;
const MAX_NUMERIC_RUN: usize = 256;
const RNG_WORDS: usize = 624;
// Longest source author name, email or date carried into a filtered commit.
const MAX_IDENTITY: usize = 320;
// Longer source subjects are replaced by a generic one.
const MAX_SUBJECT: usize = 300;
// Reserve enough room for a group of contributors without copying an unbounded body.
const MAX_COAUTHOR_BYTES: usize = 16 * 1024;
// Keep malformed input from filling the draft description.
const MAX_CREDIT_EXAMPLES: usize = 20;
const REGULAR: &str = "100644";
const ABSENT: &str = "000000";

pub fn revision(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

fn repo_name(s: &str) -> bool {
    let parts: Vec<_> = s.split('/').collect();
    parts.len() == 2
        && parts.iter().all(|part| {
            !part.is_empty()
                && *part != "."
                && *part != ".."
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        })
}

fn source_path(path: &str, apply: Apply) -> bool {
    if path.split('/').any(|p| {
        p.is_empty()
            || p.starts_with('.')
            || matches!(p, "testdata" | "models" | "weights" | "rwkv_inference")
    }) || !path
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'/'))
    {
        return false;
    }
    let selected = if apply == Apply::PatchOnly {
        ["src/", "crates/", "tests/", "benches/"]
            .iter()
            .any(|p| path.starts_with(p))
    } else {
        // The donors also carry unrelated desktop uploads and tooling. New
        // source areas can be listed here after a maintainer reviews them.
        [
            "rslib/src/scheduler/",
            "rslib/src/rwkv/",
            "rslib/src/deckconfig/",
            "rslib/src/card/",
            "rslib/src/decks/",
            "rslib/src/search/",
            "rslib/src/stats/",
            "rslib/src/storage/card/",
            "rslib/src/storage/deck/",
            "rslib/src/storage/revlog/",
            "ts/routes/deck-options/",
            "rslib/examples/rwkv_",
            "qt/aqt/rwkv_",
            "qt/tests/test_rwkv_",
        ]
        .iter()
        .any(|p| path.starts_with(p))
            || matches!(
                path,
                "proto/anki/cards.proto"
                    | "proto/anki/deck_config.proto"
                    | "proto/anki/decks.proto"
                    | "proto/anki/scheduler.proto"
                    | "proto/anki/stats.proto"
                    | "ftl/core/deck-config.ftl"
                    | "ftl/core/card-stats.ftl"
                    | "ftl/core/database-check.ftl"
                    | "rslib/src/import_export/package/apkg/import/cards.rs"
                    | "rslib/src/import_export/package/apkg/tests.rs"
            )
    };
    selected
        && !path.ends_with("/build.rs")
        && matches!(
            Path::new(path).extension().and_then(|e| e.to_str()),
            Some("rs" | "py" | "ts" | "svelte" | "proto" | "ftl" | "sql" | "css" | "scss")
        )
}

// Current donor trees have a 556 kB engine and two 0.99–1.07 MB Python
// scheduler files. Keep the general cap low for every other source path.
fn source_limit(path: &str) -> usize {
    match path {
        "rslib/src/rwkv/engine.rs" => MAX_ENGINE_BYTES,
        "qt/aqt/rwkv_scheduler.py" | "qt/tests/test_rwkv_scheduler.py" => MAX_QT_SCHEDULER_BYTES,
        _ => MAX_SOURCE_BYTES,
    }
}

fn safe_text(data: &[u8], known_rng: Option<&str>) -> bool {
    let Ok(s) = std::str::from_utf8(data) else {
        return false;
    };
    if s.contains("version https://git-lfs.github.com/spec/")
        || s.chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
    {
        return false;
    }
    let mut encoded = 0;
    for b in data {
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') {
            encoded += 1;
        } else {
            encoded = 0;
        }
        if encoded >= MAX_ENCODED_RUN {
            return false;
        }
    }
    if !encoded_lines(s) {
        return false;
    }
    // The existing 624-word RNG seed is deterministic source data. Permit
    // only a byte-for-byte copy of this declaration from the trusted target.
    if let Some((before, after)) = known_rng.and_then(|table| s.split_once(table)) {
        return ordinary_numbers(before) && ordinary_numbers(after);
    }
    ordinary_numbers(s)
}

// Encoded data wrapped across lines, bare or as quoted string chunks, is one
// run: a newline or a quote must not reset the encoded-run limit.
fn encoded_lines(s: &str) -> bool {
    let mut run = 0;
    for line in s.lines() {
        let body = line
            .trim()
            .trim_matches(|c| matches!(c, '"' | '\'' | ',' | ';' | '\\'));
        let encoded = body.len() >= MIN_ENCODED_LINE
            && body
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
        run = if encoded { run + body.len() } else { 0 };
        if run >= MAX_ENCODED_RUN {
            return false;
        }
    }
    true
}

fn ordinary_numbers(s: &str) -> bool {
    let mut numeric = 0;
    for token in s
        .split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '+' | '-' | '.'))
        .filter(|part| !part.is_empty())
    {
        if numeric_literal(token) {
            numeric += 1;
        } else {
            numeric = 0;
        }
        if numeric >= MAX_NUMERIC_RUN {
            return false;
        }
    }
    true
}

fn numeric_literal(token: &str) -> bool {
    let token = token.trim_start_matches(['+', '-']).replace('_', "");
    if token.len() >= MIN_HEX_WORD && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    let suffixes = [
        "usize", "isize", "u128", "i128", "u64", "i64", "u32", "i32", "u16", "i16", "u8", "i8",
    ];
    let integer = suffixes
        .iter()
        .find_map(|s| token.strip_suffix(s))
        .unwrap_or(&token);
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = integer.strip_prefix(prefix) {
            return !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
        }
    }
    integer
        .strip_suffix("f32")
        .or_else(|| integer.strip_suffix("f64"))
        .unwrap_or(integer)
        .parse::<f64>()
        .is_ok()
}

fn target_rng(target: &Git<'_>, path: &str) -> Result<Option<String>, String> {
    // This exception is fixed in the reviewed filter: configuration alone cannot grant new dense-data exemptions.
    // The target must already contain the exact standard 624-word seed.
    if path != "rslib/src/rwkv/engine.rs" {
        return Ok(None);
    }
    let data = target.output(&["show", &format!("HEAD:{path}")], None)?;
    if !data.status.success() {
        return Ok(None);
    }
    let text = std::str::from_utf8(&data.stdout).map_err(|e| e.to_string())?;
    const START: &str = "const TORCH_ID_RNG_INITIAL_STATE: [u32; TORCH_ID_RNG_STATE_LEN] = [";
    let table = text
        .find(START)
        .and_then(|i| text[i..].find("\n];").map(|len| &text[i..i + len + 3]));
    Ok(table
        .filter(|table| {
            let numbers = &table[START.len()..table.len() - 3];
            let mut values = numbers
                .trim()
                .trim_end_matches(',')
                .split(',')
                .map(str::trim);
            values.clone().count() == RNG_WORDS && values.all(|word| word.parse::<u32>().is_ok())
        })
        .map(str::to_owned))
}

fn check_blob(
    dir: &Git<'_>,
    id: &str,
    path: &str,
    known_rng: Option<&str>,
) -> Result<usize, String> {
    if id.bytes().all(|b| b == b'0') {
        return Ok(0);
    }
    if !revision(id) {
        return Err("invalid blob ID".into());
    }
    let size: usize = dir
        .value(&["cat-file", "-s", id])?
        .parse()
        .map_err(|_| "invalid blob size")?;
    if size > source_limit(path)
        || !safe_text(&dir.bytes(&["cat-file", "blob", id], None)?, known_rng)
    {
        return Err(format!(
            "refused non-source or oversized content at {path}; inspect the source before retrying"
        ));
    }
    Ok(size)
}

struct Change<'a> {
    path: &'a str,
    modes: [&'a str; 2],
    blobs: [&'a str; 2],
}

fn changes(raw: &[u8]) -> Result<Vec<Change<'_>>, String> {
    let raw = std::str::from_utf8(raw).map_err(|_| "non-UTF-8 source path")?;
    let mut parts = raw.split_terminator('\0');
    let mut changes = vec![];
    while let Some(header) = parts.next() {
        let cols: Vec<_> = header.trim_start_matches(':').split_whitespace().collect();
        let path = parts.next().ok_or("missing diff path")?;
        if cols.len() != 5 {
            return Err("unexpected raw Git diff".into());
        }
        changes.push(Change {
            path,
            modes: [cols[0], cols[1]],
            blobs: [cols[2], cols[3]],
        });
    }
    Ok(changes)
}

type SourceEdit = (String, [String; 2]);

#[derive(Default)]
struct Review {
    applied: Vec<String>,
    manual: Vec<String>,
    manual_edits: BTreeSet<SourceEdit>,
    excluded: BTreeMap<String, usize>,
    already: usize,
    patch: Vec<u8>,
    new_bytes: usize,
}

#[derive(Default)]
struct DroppedCredits {
    count: usize,
    examples: Vec<(String, usize, &'static str)>,
}

impl DroppedCredits {
    fn record(&mut self, sha: &str, position: usize, reason: &'static str) {
        self.count += 1;
        if self.examples.len() < MAX_CREDIT_EXAMPLES {
            self.examples.push((sha.to_owned(), position, reason));
        }
    }

    fn describe(&self, body: &mut String, source: &str) {
        if self.count == 0 {
            return;
        }
        let plural = if self.count == 1 { "" } else { "s" };
        body.push_str(&format!(
            "\n{} co-author trailer{plural} omitted:\n",
            self.count
        ));
        for (sha, position, reason) in &self.examples {
            body.push_str(&format!(
                "- [`{}`](https://github.com/{source}/commit/{sha}), trailer {position} ({reason})\n",
                &sha[..10]
            ));
        }
        if self.count > self.examples.len() {
            body.push_str(&format!(
                "Showing the first {} omissions.\n",
                self.examples.len()
            ));
        }
    }
}

#[derive(Default)]
struct RangeReview {
    commits: usize,
    applied: usize,
    manual: Vec<(String, Vec<String>)>,
    already: usize,
    excluded: BTreeMap<String, usize>,
    new_bytes: usize,
    patch_bytes: usize,
    dropped_credits: DroppedCredits,
}

impl RangeReview {
    fn add(&mut self, review: Review, file: String) -> Result<(), String> {
        self.new_bytes += review.new_bytes;
        self.patch_bytes += review.patch.len();
        if self.new_bytes > MAX_DRAFT_BYTES || self.patch_bytes > MAX_REVIEW_BYTES {
            return Err(format!(
                "total selected source or review material exceeds the draft limits ({MAX_DRAFT_BYTES} source bytes, {MAX_REVIEW_BYTES} patch bytes); review a smaller range"
            ));
        }
        self.commits += 1;
        self.applied += review.applied.len();
        self.already += review.already;
        if !review.manual.is_empty() {
            self.manual.push((file, review.manual));
        }
        for (dir, count) in review.excluded {
            *self.excluded.entry(dir).or_default() += count;
        }
        Ok(())
    }

    fn body(&self, source: &str, from: &str, tip: &str) -> String {
        let comparison = format!("https://github.com/{source}/compare/{from}...{tip}");
        let manual = self
            .manual
            .iter()
            .map(|(_, files)| files.len())
            .sum::<usize>();
        let excluded = self.excluded.values().sum::<usize>();
        let mut body = format!(
            "Review [{source} `{}`...`{}`]({comparison}). The branch preserves the authors and filtered changes of {} source commits.\n\n{} source files applied cleanly, {} already match, and {manual} need a human port. {excluded} paths fall outside the source and regular-file rules.\n",
            &from[..10],
            &tip[..10],
            self.commits,
            self.applied,
            self.already
        );
        if !self.manual.is_empty() {
            body.push_str("\nPort or explicitly skip each change, then remove its temporary patch before merging.\n");
            for (file, paths) in &self.manual {
                body.push_str(&format!("\n- `{file}`: "));
                body.push_str(
                    &paths
                        .iter()
                        .map(|p| format!("`{p}`"))
                        .collect::<Vec<_>>()
                        .join(", "),
                );
            }
            body.push('\n');
        }
        if !self.excluded.is_empty() {
            body.push_str("\nExcluded directories and path counts (each source commit is counted separately):\n");
            for (dir, count) in &self.excluded {
                body.push_str(&format!("- `{dir}`: {count}\n"));
            }
        }
        self.dropped_credits.describe(&mut body, source);
        body.push_str("\nMerge the reviewed branch with a merge commit to keep the filtered source history. The target checkpoint starts the next draft.\n\nOpened by AnkiQuest/AnkiQuest-Sync.");
        body
    }
}

fn directory(path: &str) -> String {
    let parents = path.rsplit_once('/').map_or(".", |(dir, _)| dir);
    if parents
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.' | b'-' | b'_'))
    {
        parents.split('/').take(2).collect::<Vec<_>>().join("/")
    } else {
        "(other paths)".into()
    }
}

fn review_path(source: &str, sha: &str) -> String {
    format!(
        ".ankiquest/source-ports/{}-{sha}.patch",
        source.replace('/', "-")
    )
}

/// Read GitHub's binary/size flags before an allowed remote blob can be fetched.
/// A local preview already has its donor objects and runs the same byte checks.
pub struct Filter<'a> {
    pub source: &'a str,
    pub apply: Apply,
    pub github: Option<&'a dyn GitHub>,
}

impl Filter<'_> {
    fn preflight(&self, changes: &[Change<'_>]) -> Result<(), String> {
        let Some(github) = self.github else {
            return Ok(());
        };
        let mut paths = BTreeMap::new();
        for change in changes.iter().filter(|change| {
            source_path(change.path, self.apply)
                && change.modes.iter().all(|m| matches!(*m, REGULAR | ABSENT))
        }) {
            for id in change
                .blobs
                .iter()
                .copied()
                .filter(|id| id.bytes().any(|b| b != b'0'))
            {
                let path = paths.entry(id).or_insert(change.path);
                if source_limit(change.path) < source_limit(path) {
                    *path = change.path;
                }
            }
        }
        let ids: Vec<_> = paths.keys().copied().collect();
        let metadata = github.blob_metadata(self.source, &ids)?;
        if metadata.len() != ids.len() {
            return Err("missing donor blob classification".into());
        }
        for (info, id) in metadata.iter().zip(ids) {
            let path = paths[id];
            if info.oid != id
                || info.is_binary != Some(false)
                || info.byte_size > source_limit(path)
            {
                return Err(format!(
                    "refused {path} at {id} before fetching blobs ({} bytes, binary classification {:?})",
                    info.byte_size, info.is_binary
                ));
            }
        }
        Ok(())
    }
}

fn apply_change(
    donor: &Git<'_>,
    target: &Git<'_>,
    range: [&str; 2],
    change: &Change<'_>,
    apply: Apply,
    inherited: &BTreeSet<SourceEdit>,
    review: &mut Review,
) -> Result<(), String> {
    let path = change.path;
    if !source_path(path, apply) || change.modes.iter().any(|m| !matches!(*m, REGULAR | ABSENT)) {
        *review.excluded.entry(directory(path)).or_default() += 1;
        return Ok(());
    }
    let known_rng = target_rng(target, path)?;
    check_blob(donor, change.blobs[0], path, known_rng.as_deref())?;
    check_blob(donor, change.blobs[1], path, known_rng.as_deref())?;
    if apply == Apply::Tree {
        let target_entry = target.value(&["ls-files", "--stage", "--", path])?;
        let same = target_entry.split_whitespace().nth(1) == Some(change.blobs[1]);
        if same || (target_entry.is_empty() && change.modes[1] == ABSENT) {
            review.already += 1;
            return Ok(());
        }
    }
    let patch = donor.bytes(
        &[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--text",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            range[0],
            range[1],
            "--",
            path,
        ],
        None,
    )?;
    // Applying to the index never follows a working-tree symlink, invokes a
    // source tool or leaves conflict markers. Conflicts go to human review.
    let clean = apply == Apply::Tree
        && target
            .output(
                &["apply", "--cached", "--check", "--whitespace=nowarn", "-"],
                Some(&patch),
            )?
            .status
            .success();
    let edit = (path.to_owned(), change.blobs.map(str::to_owned));
    if !clean && inherited.contains(&edit) {
        // A side parent's patch will carry this exact unresolved diff.
        return Ok(());
    }
    // Count each added line after its hunk header, including the newline. A
    // small edit to a large existing file only contributes its new content.
    let mut in_hunk = false;
    for line in patch.split(|b| *b == b'\n') {
        if line.starts_with(b"@@") {
            in_hunk = true;
        } else if in_hunk && line.starts_with(b"+") {
            review.new_bytes += line.len();
        }
    }
    if review.new_bytes > MAX_DRAFT_BYTES {
        return Err(format!(
            "total selected source exceeds {MAX_DRAFT_BYTES} bytes; review a smaller range"
        ));
    }
    if clean {
        target.bytes(
            &["apply", "--cached", "--whitespace=nowarn", "-"],
            Some(&patch),
        )?;
        review.applied.push(path.to_owned());
    } else {
        if review.patch.len() + patch.len() > MAX_REVIEW_BYTES {
            return Err(format!(
                "review patch exceeds {MAX_REVIEW_BYTES} bytes; review a smaller range"
            ));
        }
        review.patch.extend_from_slice(&patch);
        review.manual_edits.insert(edit);
        review.manual.push(path.to_owned());
    }
    Ok(())
}

pub struct Proposal {
    pub head: String,
    pub body: String,
}

pub fn validate(source: &str, from: &str, tip: &str) -> Result<(), String> {
    if repo_name(source) && revision(from) && revision(tip) {
        Ok(())
    } else {
        Err("invalid source or revision".into())
    }
}

/// Prepare the same filtered history for review previews and publication.
/// The caller's branch never moves. On failure its index is restored to HEAD.
pub fn prepare(
    donor: &Git<'_>,
    target: &Git<'_>,
    from: &str,
    tip: &str,
    filter: &Filter<'_>,
) -> Result<Proposal, String> {
    validate(filter.source, from, tip)?;
    if donor.value(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?
        == target.value(&["rev-parse", "--path-format=absolute", "--git-common-dir"])?
    {
        return Err("source and target must use separate object databases".into());
    }
    if !target
        .output(&["diff", "--cached", "--quiet"], None)?
        .status
        .success()
    {
        return Err("target index already has changes".into());
    }
    if !donor
        .output(&["merge-base", "--is-ancestor", from, tip], None)?
        .status
        .success()
    {
        return Err(
            "source no longer descends from the reviewed commit; manual review required".into(),
        );
    }
    let result = replay(donor, target, from, tip, filter);
    if result.is_err() {
        target.bytes(&["read-tree", "HEAD"], None)?;
    }
    result
}

fn stage(
    donor: &Git<'_>,
    target: &Git<'_>,
    range: [&str; 2],
    parent: &str,
    filter: &Filter<'_>,
    ancestry: &MergeAncestry,
) -> Result<(Review, String), String> {
    let [from, tip] = range;
    let raw = donor.bytes(
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            from,
            tip,
        ],
        None,
    )?;
    let mut review = Review::default();
    let mut changes_list = changes(&raw)?;
    // An upstream merge can span thousands of ordinary upstream files. Only
    // paths changed by the fork or by the merge resolution need a source port.
    // Compare tree metadata here, before asking for any blob contents.
    for upstream in &ancestry.upstream {
        let bases = donor.output(&["merge-base", "--all", from, upstream], None)?;
        if bases.status.code() == Some(1) {
            continue; // Unrelated histories have no common version to compare.
        }
        if !bases.status.success() {
            return Err(format!("cannot determine merge bases for {upstream}"));
        }
        let mut fork_paths = changed_paths(donor, upstream, tip)?;
        for base in std::str::from_utf8(&bases.stdout)
            .map_err(|e| e.to_string())?
            .lines()
        {
            fork_paths.extend(changed_paths(donor, base, from)?);
        }
        changes_list.retain(|change| fork_paths.contains(change.path));
    }
    filter.preflight(&changes_list)?;
    for change in changes_list {
        apply_change(
            donor,
            target,
            [from, tip],
            &change,
            filter.apply,
            &ancestry.pending,
            &mut review,
        )?;
    }
    let file = review_path(filter.source, tip);
    if !review.patch.is_empty() {
        if !target.value(&["ls-files", "--", &file])?.is_empty() {
            return Err(format!("unresolved patch already exists: {file}"));
        }
        stage_file(target, &file, &review.patch)?;
    }
    // Account for every staged path, type and blob before a commit can exist.
    let allowed: BTreeSet<_> = review.applied.iter().map(String::as_str).collect();
    let staged = target.bytes(
        &[
            "diff",
            "--cached",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            parent,
        ],
        None,
    )?;
    for change in changes(&staged)? {
        if change.path == file && !review.patch.is_empty() {
            continue;
        }
        if !allowed.contains(change.path) || !matches!(change.modes[1], REGULAR | ABSENT) {
            return Err("unexpected staged path or mode".into());
        }
        check_blob(
            target,
            change.blobs[1],
            change.path,
            target_rng(target, change.path)?.as_deref(),
        )?;
    }
    Ok((review, file))
}

fn changed_paths(donor: &Git<'_>, from: &str, to: &str) -> Result<BTreeSet<String>, String> {
    let paths = donor.bytes(
        &["diff", "--no-renames", "--name-only", "-z", from, to],
        None,
    )?;
    Ok(std::str::from_utf8(&paths)
        .map_err(|e| e.to_string())?
        .split_terminator('\0')
        .map(str::to_owned)
        .collect())
}

// A fork may add its own commits to an upstream branch before merging it.
// Find the newest already-carried revisions introduced by that side. Parents
// appear after their children in topological order, so an older shared commit
// is already covered when we reach it.
#[derive(Default)]
struct MergeAncestry {
    upstream: BTreeSet<String>,
    pending: BTreeSet<SourceEdit>,
}

fn merge_ancestry(
    donor: &Git<'_>,
    first: &str,
    sides: &[&str],
    known: &BTreeSet<&str>,
    deferred_at: &BTreeMap<String, BTreeSet<SourceEdit>>,
) -> Result<MergeAncestry, String> {
    let mut ancestry = MergeAncestry::default();
    for &side in sides {
        if known.contains(side) {
            ancestry.upstream.insert(side.to_owned());
            continue;
        }
        let history = donor.value(&[
            "rev-list",
            "--topo-order",
            "--parents",
            side,
            "--not",
            first,
        ])?;
        let mut covered = BTreeSet::new();
        for line in history.lines() {
            let mut fields = line.split_whitespace();
            let commit = fields.next().ok_or("missing commit in source ancestry")?;
            if let Some(edits) = deferred_at.get(commit) {
                ancestry.pending.extend(edits.iter().cloned());
            }
            if covered.remove(commit) {
                covered.extend(fields);
            } else if known.contains(commit) {
                ancestry.upstream.insert(commit.to_owned());
                covered.extend(fields);
            }
        }
    }
    Ok(ancestry)
}

fn stage_file(target: &Git<'_>, path: &str, data: &[u8]) -> Result<(), String> {
    let bytes = target.bytes(
        &["hash-object", "-w", "--stdin", "--no-filters"],
        Some(data),
    )?;
    let oid = std::str::from_utf8(&bytes)
        .map_err(|e| e.to_string())?
        .trim();
    target.bytes(
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("{REGULAR},{oid},{path}"),
        ],
        None,
    )?;
    Ok(())
}

struct Author {
    name: String,
    email: String,
    date: String,
    subject: String,
    coauthors: String,
}

fn valid_identity(field: &str) -> bool {
    !field.is_empty()
        && field.len() <= MAX_IDENTITY
        && !field
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>'))
}

fn coauthor_value(trailer: &[u8]) -> Option<&str> {
    // Include the key so an empty value is distinguishable from no trailers.
    let (_, value) = std::str::from_utf8(trailer).ok()?.split_once(':')?;
    let (name, email) = value.strip_suffix('>')?.rsplit_once(" <")?;
    (valid_identity(name)
        && valid_identity(email)
        && email.contains('@')
        && !email.chars().any(char::is_whitespace)
        && safe_text(value.as_bytes(), None))
    .then_some(value)
}

impl Author {
    fn read(donor: &Git<'_>, sha: &str, dropped: &mut DroppedCredits) -> Result<Self, String> {
        // A no-patch show can still read parent blobs on a merge. Asking log
        // for just this commit reads its author and trailers from metadata.
        let metadata = donor.bytes(&[
            "log",
            "-1",
            "--no-walk",
            "--no-use-mailmap",
            "--no-show-signature",
            "--encoding=UTF-8",
            "--format=%an%x00%ae%x00%ai%x00%s%x00%(trailers:key=Co-authored-by,separator=%x00,key_value_separator=%x3a)",
            sha,
            "--",
        ], None)?;
        let mut fields = metadata
            .strip_suffix(b"\n")
            .unwrap_or(&metadata)
            .splitn(5, |b| *b == 0);
        let mut field = || {
            fields
                .next()
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or("invalid source author metadata")
        };
        let (name, email, date, subject) = (field()?, field()?, field()?, field()?);
        let trailers = fields.next().ok_or("missing source trailer metadata")?;
        if ![name, email, date].into_iter().all(valid_identity) {
            return Err("invalid source author identity or date".into());
        }
        let mut coauthors = String::new();
        for (index, trailer) in trailers
            .split(|b| *b == 0)
            .filter(|b| !b.is_empty())
            .enumerate()
        {
            let Some(value) = coauthor_value(trailer) else {
                dropped.record(sha, index + 1, "invalid or oversized credit");
                continue;
            };
            if coauthors.len() + "Co-authored-by: \n".len() + value.len() > MAX_COAUTHOR_BYTES {
                dropped.record(sha, index + 1, "commit credit limit");
                continue;
            }
            coauthors.push_str("Co-authored-by: ");
            coauthors.push_str(value);
            coauthors.push('\n');
        }
        let subject = if subject.len() <= MAX_SUBJECT
            && !subject.chars().any(char::is_control)
            && safe_text(subject.as_bytes(), None)
        {
            subject
        } else {
            "Filtered source changes"
        };
        Ok(Self {
            name: name.to_string(),
            email: email.to_string(),
            date: date.to_string(),
            subject: subject.to_string(),
            coauthors,
        })
    }
}

fn checkpoint_message(checkpoint: &Checkpoint) -> String {
    format!(
        "chore(sync): record source checkpoint for {}\n\nSource-Port-From: {}\nSource-Port-To: {}",
        checkpoint.source, checkpoint.from, checkpoint.to
    )
}

// Filtered commits have different IDs from their sources. Only an accepted
// checkpoint can vouch for the original IDs in its own filtered parent range.
// Neither a pending proposal nor an unrelated commit trailer establishes this.
fn accepted_originals(target: &Git<'_>, base: &str) -> Result<BTreeSet<String>, String> {
    let mut accepted = BTreeSet::new();
    let paths = target.value(&[
        "ls-tree",
        "-r",
        "--name-only",
        base,
        "--",
        ".ankiquest/source-ports/checkpoints",
    ])?;
    if paths.is_empty() {
        return Ok(accepted);
    }
    let current: BTreeSet<_> = paths.lines().collect();
    let markers = target.watcher_log(base, "Source-Port-From: ", "%H %P")?;
    for line in markers.lines() {
        let Some((marker, parent)) = line.split_once(' ') else {
            continue;
        };
        if !revision(parent) {
            continue; // Generated checkpoint commits have exactly one parent.
        }
        let path = target.value(&[
            "diff-tree",
            "--no-commit-id",
            "--name-only",
            "--no-renames",
            "-r",
            parent,
            marker,
        ])?;
        if !current.contains(path.as_str()) {
            continue;
        }
        let Some(source) = path
            .strip_prefix(".ankiquest/source-ports/checkpoints/")
            .and_then(|p| p.strip_suffix(".json"))
            .filter(|s| repo_name(s))
        else {
            continue;
        };
        let checkpoint = Checkpoint::read(
            source,
            &target.value(&["show", &format!("{marker}:{path}")])?,
        )?;
        if target.value(&["show", "-s", "--no-show-signature", "--format=%B", marker])?
            != checkpoint_message(&checkpoint)
        {
            continue;
        }
        if !target
            .output(
                &["merge-base", "--is-ancestor", &checkpoint.base, parent],
                None,
            )?
            .status
            .success()
        {
            return Err(format!("invalid accepted checkpoint ancestry for {source}"));
        }
        let records = target.watcher_log(
            &format!("{}..{parent}", checkpoint.base),
            "Source-Port-Commit: ",
            "%(trailers:key=Source-Port-Commit,valueonly,separator=%x2c)",
        )?;
        for original in records.lines().filter(|s| !s.is_empty()) {
            if !revision(original) {
                return Err(format!("invalid accepted source ID at {marker}"));
            }
            accepted.insert(original.to_owned());
        }
    }
    Ok(accepted)
}

fn replay(
    donor: &Git<'_>,
    target: &Git<'_>,
    from: &str,
    tip: &str,
    filter: &Filter<'_>,
) -> Result<Proposal, String> {
    let source = filter.source;
    let base = target.value(&["rev-parse", "HEAD"])?;
    let mut report = RangeReview::default();
    if from == tip {
        return Ok(Proposal {
            head: base,
            body: report.body(source, from, tip),
        });
    }
    let commits = donor.value(&[
        "rev-list",
        "--topo-order",
        "--reverse",
        &format!("{from}..{tip}"),
    ])?;
    // A scheduled checkout starts shallow. Fetch only the trusted target's
    // commit history so previously merged upstream commits can be recognized.
    if target.value(&["rev-parse", "--is-shallow-repository"])? == "true" {
        target.bytes(
            &[
                "fetch",
                "--no-tags",
                "--unshallow",
                "--filter=tree:0",
                "origin",
                &base,
            ],
            None,
        )?;
    }
    let history = target.value(&["rev-list", &base])?;
    let accepted = accepted_originals(target, &base)?;
    let known: BTreeSet<_> = history
        .lines()
        .chain(accepted.iter().map(String::as_str))
        .collect();
    let mut filtered = BTreeMap::new();
    let mut deferred_at = BTreeMap::new();
    for sha in commits.lines() {
        if !revision(sha) {
            return Err("invalid source commit ID".into());
        }
        if known.contains(sha) {
            filtered.insert(sha.to_owned(), base.clone());
            continue;
        }
        let original = donor.value(&["show", "-s", "--no-show-signature", "--format=%P", sha])?;
        let originals: Vec<_> = original.split_whitespace().collect();
        if originals.is_empty() || !originals.iter().all(|p| revision(p)) {
            return Err(
                "source commit has an unexpected parent; inspect this range manually".into(),
            );
        }
        let mut parents = Vec::new();
        for prior in &originals {
            let parent = filtered.get(*prior).unwrap_or(&base);
            if !parents.contains(parent) {
                parents.push(parent.clone());
            }
        }
        target.bytes(&["read-tree", &parents[0]], None)?;
        let ancestry = merge_ancestry(donor, originals[0], &originals[1..], &known, &deferred_at)?;
        let (mut review, file) = stage(
            donor,
            target,
            [originals[0], sha],
            &parents[0],
            filter,
            &ancestry,
        )?;
        if !review.manual_edits.is_empty() {
            deferred_at.insert(sha.to_owned(), std::mem::take(&mut review.manual_edits));
        }
        report.add(review, file)?;
        // A source merge may bring in side-branch changes that need manual work.
        // Carry their individual review patches through to the final draft.
        for other in parents.iter().skip(1) {
            let data = target.bytes(
                &["ls-tree", "-r", "-z", other, ".ankiquest/source-ports/"],
                None,
            )?;
            for record in data.split(|c| *c == 0).filter(|r| !r.is_empty()) {
                let record = std::str::from_utf8(record).map_err(|e| e.to_string())?;
                let (header, path) = record
                    .split_once('\t')
                    .ok_or("invalid filtered tree entry")?;
                if path.ends_with(".patch") {
                    let parts: Vec<_> = header.split_whitespace().collect();
                    let [REGULAR, "blob", id] = parts.as_slice() else {
                        return Err("unexpected filtered patch mode".into());
                    };
                    target.bytes(
                        &[
                            "update-index",
                            "--add",
                            "--cacheinfo",
                            &format!("{REGULAR},{id},{path}"),
                        ],
                        None,
                    )?;
                }
            }
        }
        let author = Author::read(donor, sha, &mut report.dropped_credits)?;
        let message = format!(
            "{}\n\n{}Source-Port-Commit: {sha}\n",
            author.subject, author.coauthors
        );
        let tree = target.value(&["write-tree"])?;
        let id = target.commit_tree(
            &tree,
            &parents,
            &message,
            Some((&author.name, &author.email)),
            &author.date,
        )?;
        filtered.insert(sha.to_owned(), id);
    }
    let parent = filtered
        .get(tip)
        .ok_or("source range did not contain its tip")?;
    target.bytes(&["read-tree", parent], None)?;
    let checkpoint = Checkpoint {
        source: source.into(),
        from: from.into(),
        to: tip.into(),
        base,
    };
    stage_file(
        target,
        &Checkpoint::path(source),
        checkpoint.json()?.as_bytes(),
    )?;
    let tree = target.value(&["write-tree"])?;
    let date = donor.value(&["show", "-s", "--no-show-signature", "--format=%ai", tip])?;
    let message = format!("{}\n", checkpoint_message(&checkpoint));
    let head = target.commit_tree(&tree, std::slice::from_ref(parent), &message, None, &date)?;
    Ok(Proposal {
        head,
        body: report.body(source, from, tip),
    })
}
