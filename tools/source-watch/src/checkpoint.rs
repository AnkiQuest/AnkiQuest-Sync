// SPDX-License-Identifier: AGPL-3.0-or-later

//! The checkpoint is written by a filtered proposal and travels with its review.

use serde::{Deserialize, Serialize};

use crate::source_port::revision;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Checkpoint {
    pub source: String,
    pub from: String,
    pub to: String,
    pub base: String,
}

impl Checkpoint {
    pub fn path(source: &str) -> String {
        format!(".ankiquest/source-ports/checkpoints/{source}.json")
    }

    pub fn read(source: &str, text: &str) -> Result<Self, String> {
        let value: Self =
            serde_json::from_str(text).map_err(|e| format!("invalid source checkpoint: {e}"))?;
        if value.source != source
            || ![&value.from, &value.to, &value.base]
                .into_iter()
                .all(|sha| revision(sha))
            || value.from == value.to
        {
            return Err("source checkpoint has an invalid source or revision".into());
        }
        Ok(value)
    }

    pub fn json(&self) -> Result<String, String> {
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        Ok(text)
    }
}

/// Reviewed full-tree ancestry is distinct from an older source-patch range.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryCheckpoint {
    pub source: String,
    pub filter: String,
    pub from: String,
    pub to: String,
    pub base: String,
    pub previous_filtered: String,
    pub filtered: String,
}

impl HistoryCheckpoint {
    pub fn path(source: &str) -> String {
        format!(".ankiquest/source-ports/history/{source}.json")
    }

    pub fn read(source: &str, text: &str) -> Result<Self, String> {
        let value: Self =
            serde_json::from_str(text).map_err(|e| format!("invalid history checkpoint: {e}"))?;
        if value.source != source
            || value.filter != crate::source_port::history::VERSION
            || ![
                &value.from,
                &value.to,
                &value.base,
                &value.previous_filtered,
                &value.filtered,
            ]
            .into_iter()
            .all(|sha| revision(sha))
        {
            return Err("history checkpoint uses an unknown filter, source or revision".into());
        }
        Ok(value)
    }

    pub fn json(&self) -> Result<String, String> {
        let mut text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        text.push('\n');
        Ok(text)
    }
}
