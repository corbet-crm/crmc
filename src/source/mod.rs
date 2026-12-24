// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! The configured sources: each gives an [`Input`], and the subjects of its things when asked.

mod inventory;
mod jmap;

use crate::config::SourceConfig;
use crate::error::{Error, Result};
use crml::Input;
use std::collections::HashMap;
use std::path::PathBuf;

/// What a source held, for `crmc check`.
#[derive(Debug, Default)]
pub struct Read {
    pub input: Input,
    /// What could not be read, in plain words.
    pub notes: Vec<String>,
}

/// One configured source and what it remembers between two reads.
pub enum Source {
    Inventory {
        name: String,
        path: PathBuf,
        held: Option<(inventory::Stamp, Input)>,
    },
    Jmap(Box<jmap::Jmap>, String),
}

impl Source {
    pub fn new(config: &SourceConfig) -> Source {
        match config {
            SourceConfig::Inventory { name, path } => Source::Inventory {
                name: name.clone(),
                path: path.clone(),
                held: None,
            },
            SourceConfig::Jmap {
                name,
                url,
                user,
                password,
                accounts,
            } => Source::Jmap(
                Box::new(jmap::Jmap::new(name, url, user, password, accounts)),
                name.clone(),
            ),
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Source::Inventory { name, .. } | Source::Jmap(_, name) => name,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Source::Inventory { .. } => "inventory",
            Source::Jmap(..) => "jmap",
        }
    }

    fn named(&self, e: Error) -> Error {
        Error(format!("source {}: {e}", self.name()))
    }

    /// Everything the source holds now.
    pub fn read(&mut self, now: i64) -> Result<Read> {
        let read = match self {
            Source::Inventory { name, path, held } => {
                let stamp = inventory::stamp(path);
                match held {
                    Some((known, input)) if stamp.is_some() && Some(&*known) == stamp.as_ref() => {
                        Ok(input.clone())
                    }
                    _ => {
                        *held = None;
                        inventory::read(name, path).inspect(|input| {
                            *held = stamp.map(|s| (s, input.clone()));
                        })
                    }
                }
                .map(|input| Read {
                    input,
                    notes: Vec::new(),
                })
            }
            Source::Jmap(server, _) => server.read(now).map(|(input, notes)| Read { input, notes }),
        };
        read.map_err(|e| self.named(e))
    }

    /// Subjects and event titles by the id in the source's pointers.
    pub fn subjects(&self, ids: &[&str]) -> Result<HashMap<String, String>> {
        let found = match self {
            Source::Inventory { path, .. } => inventory::subjects(path, ids),
            Source::Jmap(server, _) => server.subjects(ids),
        };
        found.map_err(|e| self.named(e))
    }
}
