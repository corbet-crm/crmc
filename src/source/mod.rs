// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The configured sources: each gives an [`Input`], and the subjects of its things when asked.

mod inventory;
mod jmap;

use crate::config::SourceConfig;
use crate::error::{Error, Result};
use crml::Input;
use std::collections::HashMap;

/// What a source held, for `crmc check`.
#[derive(Debug, Default)]
pub struct Read {
    pub input: Input,
    /// What could not be read, in plain words.
    pub notes: Vec<String>,
}

fn named(source: &SourceConfig, e: Error) -> Error {
    Error(format!("source {}: {e}", source.name()))
}

pub fn read(source: &SourceConfig, now: i64) -> Result<Read> {
    let read = match source {
        SourceConfig::Inventory { name, path } => inventory::read(name, path).map(|input| Read {
            input,
            notes: Vec::new(),
        }),
        SourceConfig::Jmap {
            name,
            url,
            user,
            password,
            accounts,
        } => jmap::Jmap {
            name,
            url,
            user,
            password,
            accounts,
        }
        .read(now)
        .map(|(input, notes)| Read { input, notes }),
    };
    read.map_err(|e| named(source, e))
}

/// Subjects and event titles by the id in the source's pointers.
pub fn subjects(source: &SourceConfig, ids: &[&str]) -> Result<HashMap<String, String>> {
    let found = match source {
        SourceConfig::Inventory { path, .. } => inventory::subjects(path, ids),
        SourceConfig::Jmap {
            name,
            url,
            user,
            password,
            accounts,
        } => jmap::Jmap {
            name,
            url,
            user,
            password,
            accounts,
        }
        .subjects(ids),
    };
    found.map_err(|e| named(source, e))
}
