// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! `crmc.toml`: the rules and the sources.

use crate::error::{Error, Result};
use crate::signin::Provider;
use crml::RulesConfig;
use serde::Deserialize;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub rules: RulesConfig,
    /// The calling code for telephone numbers written without one, as `41`.
    pub country: Option<String>,
    /// The IANA time zone in which times of events without one are read, as `Europe/Zurich`; else UTC.
    pub zone: Option<String>,
    /// The most card text and cards of all address books together: what is held in memory.
    #[serde(default = "max_bytes")]
    pub max_bytes: usize,
    #[serde(default = "max_cards")]
    pub max_cards: usize,
    #[serde(default)]
    pub source: Vec<SourceConfig>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum SourceConfig {
    /// A file written by `cmli survey`.
    Inventory { name: String, path: PathBuf },
    /// A JMAP server: mail headers, calendar events and address book cards.
    Jmap {
        name: String,
        url: String,
        /// With `password`, for a server without an identity provider.
        user: Option<String>,
        /// `env:NAME` or `file:PATH`.
        password: Option<String>,
        /// The identity provider to sign in at (`crmc sign-in`), with `client`.
        issuer: Option<String>,
        /// The id this program has at the provider.
        client: Option<String>,
        /// The session file; else the one the tools share.
        session: Option<PathBuf>,
        /// The scopes asked for; else `openid email profile offline_access`.
        scopes: Option<Vec<String>>,
        /// What the four above come to, once checked.
        #[serde(skip)]
        provider: Option<Box<Provider>>,
        accounts: Vec<String>,
        #[serde(default = "max_bytes")]
        max_bytes: usize,
        #[serde(default = "max_cards")]
        max_cards: usize,
    },
    /// A vCard file, or a folder of them.
    Vcard {
        name: String,
        path: PathBuf,
        #[serde(default = "max_bytes")]
        max_bytes: usize,
        #[serde(default = "max_cards")]
        max_cards: usize,
    },
    /// A CardDAV server: its address books.
    Carddav {
        name: String,
        url: String,
        user: String,
        /// `env:NAME` or `file:PATH`.
        password: String,
        /// Further hosts the password may go to, as `host` or `host:port`.
        #[serde(default)]
        also: Vec<String>,
        #[serde(default = "max_bytes")]
        max_bytes: usize,
        #[serde(default = "max_cards")]
        max_cards: usize,
    },
}

/// The most card text read from one source, unless it says otherwise.
pub const MAX_BYTES: usize = 64 << 20;
/// The most cards read from one source, unless it says otherwise.
pub const MAX_CARDS: usize = 200_000;

fn max_bytes() -> usize {
    MAX_BYTES
}

fn max_cards() -> usize {
    MAX_CARDS
}

impl SourceConfig {
    pub fn name(&self) -> &str {
        match self {
            SourceConfig::Inventory { name, .. }
            | SourceConfig::Jmap { name, .. }
            | SourceConfig::Vcard { name, .. }
            | SourceConfig::Carddav { name, .. } => name,
        }
    }
}

/// The file named, else `$CRMC_CONFIG`, else the user's own: `$XDG_CONFIG_HOME/crmc/crmc.toml`, or
/// `~/.config/crmc/crmc.toml`. Never one that merely lies in the current folder: it could name a server of its
/// own and have the password sent there.
pub fn locate(named: Option<PathBuf>) -> Result<PathBuf> {
    let env = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(path) = named.or_else(|| env("CRMC_CONFIG")) {
        return Ok(path);
    }
    // a relative value would lead back into the current folder
    let absolute = |name: &str| env(name).filter(|p| p.is_absolute());
    absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|h| h.join(".config")))
        .map(|h| h.join("crmc/crmc.toml"))
        .filter(|p| p.is_file())
        .ok_or_else(|| Error("no configuration: name one with --config (see the README)".into()))
}

/// A path as written in the file: `~/` is the home directory, a relative path starts at the file's folder.
pub fn resolve(base: &Path, path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => base.join(path),
    }
}

/// Resolves the file a password is read from.
fn password_at(base: &Path, password: &mut String) -> Result<()> {
    if let Some(file) = password.strip_prefix("file:") {
        *password = format!("file:{}", resolve(base, Path::new(file)).display());
    } else if !password.starts_with("env:") {
        return Err(Error(
            "a password is written as env:NAME or file:PATH".into(),
        ));
    }
    Ok(())
}

impl Config {
    /// The server of `sign-in` and `sign-out`: the source named, else the first that has a provider.
    pub fn sign_in(&self, named: Option<&str>) -> Result<(&str, &Provider)> {
        self.source
            .iter()
            .filter(|s| named.is_none_or(|n| s.name() == n))
            .find_map(|s| match s {
                SourceConfig::Jmap {
                    url,
                    provider: Some(provider),
                    ..
                } => Some((url.as_str(), &**provider)),
                _ => None,
            })
            .ok_or_else(|| Error("no such source with an issuer and a client".into()))
    }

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
        if config
            .zone
            .as_deref()
            .is_some_and(|z| calz::zone(z).is_none())
        {
            return Err(Error(
                "`zone` is not a time zone of the zone database".into(),
            ));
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
        // for the advice, which may be followed from another folder than this one
        let full = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
        // one for each session file
        let mut renewals = HashMap::<PathBuf, Arc<AtomicBool>>::new();
        for source in &mut config.source {
            let named = source.name().to_owned();
            match source {
                SourceConfig::Inventory { path, .. } | SourceConfig::Vcard { path, .. } => {
                    *path = resolve(base, path);
                }
                SourceConfig::Carddav { password, .. } => password_at(base, password)?,
                SourceConfig::Jmap {
                    user,
                    password,
                    issuer,
                    client,
                    session,
                    scopes,
                    provider,
                    ..
                } => {
                    let by_password = user.is_some() || password.is_some();
                    let by_provider = issuer.is_some()
                        || client.is_some()
                        || session.is_some()
                        || scopes.is_some();
                    if by_password && by_provider {
                        return Err(Error(
                            "a server takes either user and password or issuer and client, not both"
                                .into(),
                        ));
                    }
                    if by_provider {
                        let (Some(issuer), Some(client)) = (issuer.take(), client.take()) else {
                            return Err(Error("a sign-in needs both issuer and client".into()));
                        };
                        let mut own = Provider {
                            issuer,
                            client,
                            session: session.take().map(|file| resolve(base, &file)),
                            scopes: scopes.take(),
                            source: named,
                            config: full.clone(),
                            renewed: Default::default(),
                        };
                        // without a path the source says so when it is asked
                        if let Ok(file) = own.file() {
                            let file = std::path::absolute(&file).unwrap_or(file);
                            own.renewed = renewals.entry(file).or_default().clone();
                        }
                        *provider = Some(Box::new(own));
                        continue;
                    }
                    let (Some(_), Some(password)) = (user, password) else {
                        return Err(Error(
                            "a server needs user and password, or issuer and client".into(),
                        ));
                    };
                    password_at(base, password)?;
                }
            }
        }
        Ok(config)
    }
}
