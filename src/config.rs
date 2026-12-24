// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! `crmc.toml`: the rules and the sources.

use crate::error::{Error, Result};
use crml::RulesConfig;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub rules: RulesConfig,
    pub source: Vec<SourceConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum SourceConfig {
    /// A file written by `cmli survey`.
    Inventory { name: String, path: PathBuf },
    /// A JMAP server: mail headers, calendar events and address book cards.
    #[allow(dead_code)]
    Jmap {
        name: String,
        url: String,
        user: String,
        /// `env:NAME` or `file:PATH`.
        password: String,
        accounts: Vec<String>,
    },
}

impl SourceConfig {
    pub fn name(&self) -> &str {
        match self {
            SourceConfig::Inventory { name, .. } | SourceConfig::Jmap { name, .. } => name,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            SourceConfig::Inventory { .. } => "inventory",
            SourceConfig::Jmap { .. } => "jmap",
        }
    }
}

/// The file named, else `$CRMC_CONFIG`, `./crmc.toml`, `$XDG_CONFIG_HOME/crmc/crmc.toml`, `~/.config/crmc/crmc.toml`.
pub fn locate(named: Option<PathBuf>) -> Result<PathBuf> {
    let env = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = named.or_else(|| env("CRMC_CONFIG")) {
        return Ok(path);
    }
    let home = env("XDG_CONFIG_HOME").or_else(|| env("HOME").map(|h| h.join(".config")));
    [
        Some(PathBuf::from("crmc.toml")),
        home.map(|h| h.join("crmc/crmc.toml")),
    ]
    .into_iter()
    .flatten()
    .find(|p| p.is_file())
    .ok_or_else(|| Error("no configuration: name one with --config (see the README)".into()))
}

/// A path as written in the file: `~/` is the home directory, a relative path starts at the file's folder.
pub fn resolve(base: &Path, path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => base.join(path),
    }
}

impl Config {
    pub fn read(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error(format!("the configuration cannot be read: {}", e.kind())))?;
        // the parser quotes the line it refuses, which may hold an address
        let mut config: Config = toml::from_str(&text).map_err(|e| {
            let line = e.span().map_or(0, |s| {
                text[..s.start.min(text.len())].matches('\n').count() + 1
            });
            Error(format!("the configuration is not understood (line {line})"))
        })?;
        if config.source.is_empty() {
            return Err(Error("the configuration names no [[source]]".into()));
        }
        let mut names = BTreeSet::new();
        if !config
            .source
            .iter()
            .all(|s| !s.name().is_empty() && names.insert(s.name().to_owned()))
        {
            return Err(Error("every source needs a name of its own".into()));
        }
        let base = path.parent().unwrap_or(Path::new("."));
        for source in &mut config.source {
            match source {
                SourceConfig::Inventory { path, .. } => *path = resolve(base, path),
                SourceConfig::Jmap { password, .. } => {
                    if let Some(file) = password.strip_prefix("file:") {
                        *password = format!("file:{}", resolve(base, Path::new(file)).display());
                    } else if !password.starts_with("env:") {
                        return Err(Error(
                            "a password is written as env:NAME or file:PATH".into(),
                        ));
                    }
                }
            }
        }
        Ok(config)
    }
}
