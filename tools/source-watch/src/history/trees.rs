// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::{BTreeMap, BTreeSet};

use crate::source_port::{Filter, revision, safe_text, source_limit};
use crate::workspace::Git;

const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
// Git blob ID of the exact 624-word RNG declaration already shipped by AnkiQuest.
const RNG_TABLE: &str = "a43ae04c46700399de78a1af29a24d47d260bc79";
const RNG_START: &str = "const TORCH_ID_RNG_INITIAL_STATE: [u32; TORCH_ID_RNG_STATE_LEN] = [";

fn history_limit(path: &str) -> usize {
    // Historical versions of these two source files predate the current
    // module split. Every copy still passes the same byte-content inspection.
    match path {
        "rslib/src/rwkv/mod.rs" => 512 * 1024,
        "uv.lock" => 640 * 1024,
        _ => source_limit(path),
    }
}

#[derive(Clone)]
struct Entry {
    mode: String,
    kind: String,
    id: String,
    name: Vec<u8>,
}

fn entries(raw: &[u8]) -> Result<Vec<Entry>, String> {
    let mut list = Vec::new();
    for row in raw.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = row
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("invalid tree entry")?;
        let header = std::str::from_utf8(&row[..tab]).map_err(|_| "invalid tree header")?;
        let mut fields = header.split(' ');
        let (mode, kind, id) = (
            fields.next().unwrap_or(""),
            fields.next().unwrap_or(""),
            fields.next().unwrap_or(""),
        );
        if !matches!(
            (mode, kind),
            ("040000", "tree") | ("100644" | "100755" | "120000", "blob") | ("160000", "commit")
        ) || !revision(id)
            || fields.next().is_some()
            || row.len() == tab + 1
        {
            return Err("invalid Git tree mode, name or object".into());
        }
        list.push(Entry {
            mode: mode.into(),
            kind: kind.into(),
            id: id.into(),
            name: row[tab + 1..].into(),
        });
    }
    Ok(list)
}

/// A checked content ID can occur at several paths. Apply the smallest size
/// limit and grant the RNG exception only if every use is the reviewed engine.
struct Blob {
    path: String,
    limit: usize,
    engine: bool,
}

fn model_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or("");
    matches!(
        name,
        "time_head.json" | "weights.json" | "model.safetensors.index.json"
    ) || matches!(
        name.rsplit_once('.').map(|(_, ext)| ext),
        Some(
            "bin"
                | "ckpt"
                | "onnx"
                | "pt"
                | "pth"
                | "gguf"
                | "safetensors"
                | "tflite"
                | "npy"
                | "npz"
                | "pkl"
        )
    )
}

fn model_json(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(map) => map.iter().any(|(key, value)| {
            matches!(
                key.to_ascii_lowercase().as_str(),
                "weights" | "state_dict" | "weight_map" | "tensors"
            ) && matches!(
                value,
                serde_json::Value::Array(_) | serde_json::Value::Object(_)
            ) || model_json(value)
        }),
        serde_json::Value::Array(items) => items.iter().any(model_json),
        _ => false,
    }
}

fn checked_text(target: &Git<'_>, data: &[u8], engine: bool) -> Result<bool, String> {
    let Ok(text) = std::str::from_utf8(data) else {
        return Ok(false);
    };
    if matches!(text.trim_start().as_bytes().first(), Some(b'{' | b'['))
        && serde_json::from_slice(data).is_ok_and(|value| model_json(&value))
    {
        return Ok(false);
    }
    let mut exact_table = None;
    if engine
        && let Some(start) = text.find(RNG_START)
        && let Some(end) = text[start..].find("\n];")
    {
        let table = &text[start..start + end + 3];
        let id = target.bytes(&["hash-object", "--stdin"], Some(table.as_bytes()))?;
        if id.strip_suffix(b"\n") == Some(RNG_TABLE.as_bytes()) {
            exact_table = Some(table);
        }
    }
    Ok(safe_text(data, exact_table))
}

pub(super) struct Catalogue<'r, 'p> {
    donor: &'r Git<'p>,
    target: &'r Git<'p>,
    trusted: &'r BTreeSet<String>,
    excluded: &'r BTreeSet<String>,
    pub omitted: BTreeSet<String>,
    trees: BTreeMap<String, Vec<Entry>>,
    inspected: BTreeSet<(String, Vec<u8>)>,
    blobs: BTreeMap<String, Blob>,
    written: BTreeMap<String, String>,
}

impl<'r, 'p> Catalogue<'r, 'p> {
    pub fn new(
        donor: &'r Git<'p>,
        target: &'r Git<'p>,
        trusted: &'r BTreeSet<String>,
        excluded: &'r BTreeSet<String>,
    ) -> Self {
        Self {
            donor,
            target,
            trusted,
            excluded,
            omitted: BTreeSet::new(),
            trees: BTreeMap::new(),
            inspected: BTreeSet::new(),
            blobs: BTreeMap::new(),
            written: BTreeMap::new(),
        }
    }

    pub fn inspect(&mut self, tree: &str, prefix: &[u8]) -> Result<(), String> {
        if self.trusted.contains(tree) || !self.inspected.insert((tree.into(), prefix.to_owned())) {
            return Ok(());
        }
        if !self.trees.contains_key(tree) {
            self.trees.insert(
                tree.into(),
                entries(&self.donor.bytes(&["ls-tree", "-z", tree], None)?)?,
            );
        }
        for entry in self.trees[tree].clone() {
            if self.excluded.contains(&entry.id) {
                if entry.kind != "blob" {
                    return Err("exclusion does not name a blob".into());
                }
                self.omitted.insert(entry.id);
                continue;
            }
            if self.trusted.contains(&entry.id) || entry.kind == "commit" {
                continue;
            }
            let mut path = prefix.to_vec();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(&entry.name);
            if entry.kind == "tree" {
                self.inspect(&entry.id, &path)?;
                continue;
            }
            let path = String::from_utf8_lossy(&path);
            if model_path(&path) {
                return Err(format!(
                    "unreviewed model or binary path {:?} ({})",
                    path, entry.id
                ));
            }
            let limit = history_limit(&path);
            let engine = matches!(
                path.as_ref(),
                "rslib/src/rwkv/engine.rs" | "rslib/src/rwkv/mod.rs"
            );
            let sample = self.blobs.entry(entry.id).or_insert_with(|| Blob {
                path: path.to_string(),
                limit,
                engine,
            });
            if limit < sample.limit {
                sample.path = path.into_owned();
                sample.limit = limit;
            }
            sample.engine &= engine;
        }
        Ok(())
    }

    pub fn copy_blobs(&self, filter: &Filter<'_>) -> Result<(), String> {
        let ids: Vec<_> = self.blobs.keys().map(String::as_str).collect();
        let partial = self.donor.has_promisor()?;
        if let Some(api) = filter.github {
            let metadata = api.blob_metadata(filter.source, &ids)?;
            if metadata.len() != ids.len() {
                return Err("missing donor blob classification".into());
            }
            for (record, &id) in metadata.iter().zip(&ids) {
                let blob = &self.blobs[id];
                if record.oid != id
                    || record.is_binary != Some(false)
                    || record.byte_size > blob.limit
                {
                    return Err(format!(
                        "unreviewed binary, oversized or unclassified blob {id} at {:?}",
                        blob.path
                    ));
                }
            }
        } else if partial {
            return Err("a partial donor clone requires a remote content classification before reading blobs".into());
        }
        if partial && !ids.is_empty() {
            self.fetch_classified(&ids)?;
        }
        for id in ids {
            let blob = &self.blobs[id];
            let size: usize = self
                .donor
                .value(&["cat-file", "-s", id])?
                .parse()
                .map_err(|_| "invalid blob size")?;
            if size > blob.limit {
                return Err(format!("oversized blob {id} at {:?}", blob.path));
            }
            let data = self.donor.bytes(&["cat-file", "blob", id], None)?;
            if data.len() != size || !checked_text(self.target, &data, blob.engine)? {
                return Err(format!(
                    "refused binary, encoded or model data {id} at {:?}",
                    blob.path
                ));
            }
            let written = self
                .target
                .bytes(&["hash-object", "-w", "--stdin"], Some(&data))?;
            if written.strip_suffix(b"\n") != Some(id.as_bytes()) {
                return Err("copied blob ID changed".into());
            }
        }
        Ok(())
    }

    /// Ask for only approved blob IDs, in batches. Letting each cat-file
    /// invocation fetch its own missing object would take hours on a first run.
    fn fetch_classified(&self, ids: &[&str]) -> Result<(), String> {
        let remotes = self
            .donor
            .value(&["config", "--get-regexp", r"^remote\..*\.promisor$"])?;
        let names: Vec<_> = remotes
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(' ')?;
                if value != "true" {
                    return None;
                }
                key.strip_prefix("remote.")?.strip_suffix(".promisor")
            })
            .collect();
        let [remote] = names.as_slice() else {
            return Err("expected one read-only donor remote".into());
        };
        if remote.starts_with('-') || remote.is_empty() {
            return Err("invalid donor remote".into());
        }
        for batch in ids.chunks(128) {
            let wants = batch.join("\n") + "\n";
            self.donor.bytes(
                &[
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--recurse-submodules=no",
                    "--filter=blob:none",
                    "--stdin",
                    remote,
                ],
                Some(wants.as_bytes()),
            )?;
        }
        Ok(())
    }

    pub fn write_tree(&mut self, tree: &str) -> Result<String, String> {
        if self.trusted.contains(tree) {
            return Ok(tree.into());
        }
        if let Some(written) = self.written.get(tree) {
            return Ok(written.clone());
        }
        let mut bytes = Vec::new();
        for entry in self
            .trees
            .get(tree)
            .ok_or("uninspected source tree")?
            .clone()
        {
            if self.excluded.contains(&entry.id) {
                continue;
            }
            let mut id = entry.id.clone();
            if entry.kind == "tree" {
                id = self.write_tree(&id)?;
                if id == EMPTY_TREE && id != entry.id {
                    continue;
                }
            }
            bytes.extend_from_slice(format!("{} {} {id}\t", entry.mode, entry.kind).as_bytes());
            bytes.extend_from_slice(&entry.name);
            bytes.push(0);
        }
        let out = self.target.bytes(&["mktree", "-z"], Some(&bytes))?;
        let id = String::from_utf8(out)
            .map_err(|_| "invalid tree ID")?
            .trim()
            .to_owned();
        self.written.insert(tree.into(), id.clone());
        Ok(id)
    }

    /// An independent walk protects against mistakes in tree reconstruction.
    /// The publishing side must know exactly where every newly reachable blob came from.
    pub fn audit(&self, head: &str) -> Result<(), String> {
        let new = self.target.bytes(
            &[
                "rev-list",
                "--objects",
                "--no-object-names",
                head,
                "--not",
                "HEAD",
            ],
            None,
        )?;
        let objects = std::str::from_utf8(&new).map_err(|_| "invalid reachability list")?;
        let names: Vec<_> = objects.lines().collect();
        for batch in names.chunks(64) {
            let input = batch.join("\n") + "\n";
            let types = self.target.bytes(
                &["cat-file", "--batch-check=%(objectname) %(objecttype)"],
                Some(input.as_bytes()),
            )?;
            let rows = std::str::from_utf8(&types).map_err(|_| "invalid reachable object")?;
            if rows.lines().count() != batch.len() {
                return Err("incomplete reachability audit".into());
            }
            for row in rows.lines() {
                let (id, kind) = row.split_once(' ').ok_or("invalid reachable object")?;
                if self.excluded.contains(id) {
                    return Err(format!("excluded object reachable from filtered tip: {id}"));
                }
                match kind {
                    "tree" | "commit" => {}
                    // A range walk can include a blob used on both sides
                    // after their common ancestor, including under another name.
                    "blob" if self.trusted.contains(id) || self.blobs.contains_key(id) => {}
                    _ => {
                        return Err(format!(
                            "unverified object reachable from filtered tip: {id} {kind}"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}
