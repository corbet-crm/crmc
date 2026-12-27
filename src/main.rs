// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! `crmc`: who the owner's people are and when there was last contact. It only reads.

#![forbid(unsafe_code)]

mod answer;
mod books;
mod config;
mod error;
mod mcp;
mod signin;
mod source;
mod text;

use answer::{Crm, PeopleQuery};
use clap::{Parser, Subcommand};
use error::{Error, Result};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "crmc",
    version,
    about = "Your people and when you last had contact, from mail, calendar and address book. Reads only."
)]
struct Cli {
    /// The configuration file (else $CRMC_CONFIG, else ~/.config/crmc/crmc.toml).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Answer as JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Answer as of this day (YYYY-MM-DD) instead of now.
    #[arg(long, global = true)]
    now: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The people, with first and last contact.
    People(PeopleQuery),
    /// Everything about one person, with the timeline.
    Person {
        /// An address, or part of a name or address.
        who: String,
        /// Read the subjects at the source.
        #[arg(long)]
        subjects: bool,
    },
    /// Organisations with their people.
    Orgs,
    /// Addresses that may be one person.
    Duplicates,
    /// Try every configured source.
    Check,
    /// The address books of the configuration.
    Books,
    /// One person of the proposed book made from all books.
    Card {
        /// An id, a mail address, a telephone number, or words of the card.
        who: String,
        /// Longer texts, every field with its source, and the source cards.
        #[arg(long)]
        full: bool,
        /// The original text of every source card, a piece at a time.
        #[arg(long)]
        originals: bool,
        /// Go on with the originals from this character.
        #[arg(long, default_value_t = 0, requires = "originals")]
        from: usize,
    },
    /// Join the address books into a proposed one. Writes to no server.
    Plan {
        /// Write the whole proposal to this file.
        #[arg(long)]
        out: Option<PathBuf>,
        /// List the joins that rest on little, not the pairs left apart.
        #[arg(long)]
        weak: bool,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Serve the same questions over MCP on standard input and output.
    Mcp,
    /// Sign in at the identity provider of a source: shows an address and a code, and waits.
    SignIn {
        /// The source; else the first that has a provider.
        #[arg(long)]
        source: Option<String>,
    },
    /// End that sign-in, at the provider and on this machine.
    SignOut {
        #[arg(long)]
        source: Option<String>,
    },
}

fn clock() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn run(cli: Cli) -> Result<ExitCode> {
    let fixed = match &cli.now {
        Some(day) => Some(
            crml::time::parse(day).ok_or_else(|| Error("--now takes a day: YYYY-MM-DD".into()))?,
        ),
        None => None,
    };
    let now = fixed.unwrap_or_else(clock);
    let path = config::locate(cli.config)?;
    let config = config::Config::read(&path)?;
    match &cli.command {
        Command::SignIn { source } => {
            let (url, provider) = config.sign_in(source.as_deref())?;
            signin::sign_in(url, provider)?;
            return Ok(ExitCode::SUCCESS);
        }
        Command::SignOut { source } => {
            let (url, provider) = config.sign_in(source.as_deref())?;
            signin::sign_out(url, provider)?;
            return Ok(ExitCode::SUCCESS);
        }
        _ => {}
    }
    let mut crm = Crm::new(config, now)?;
    let mut answer = match cli.command {
        Command::People(q) => crm.people(&q)?,
        Command::Person { who, subjects } => crm.person(&who, subjects)?,
        Command::Orgs => crm.orgs()?,
        Command::Duplicates => crm.duplicates()?,
        Command::Check => crm.check(),
        Command::Books => crm.shelf.books(&crm.config)?,
        Command::Card {
            who,
            full,
            originals,
            from,
        } => crm
            .shelf
            .card(&crm.config, &who, full, originals.then_some(from))?,
        Command::Plan {
            out,
            weak,
            offset,
            limit,
        } => {
            if let Some(path) = out {
                // it holds every card: for the owner only, and never over a file that is there
                use std::os::unix::fs::OpenOptionsExt as _;
                // first, so that a failure leaves no empty file in the way of the next try
                crm.shelf.propose(&crm.config)?;
                let file = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|e| {
                        Error(format!("the proposal could not be written: {}", e.kind()))
                    })?;
                crm.shelf.write(&mut std::io::BufWriter::new(file))?;
            }
            crm.shelf.suggestions(&crm.config, weak, offset, limit)?
        }
        Command::SignIn { .. } | Command::SignOut { .. } => unreachable!("handled above"),
        Command::Mcp => {
            mcp::serve(
                &mut crm,
                fixed,
                std::io::stdin().lock(),
                std::io::stdout().lock(),
            )
            .map_err(|e| Error(format!("standard input or output: {}", e.kind())))?;
            return Ok(ExitCode::SUCCESS);
        }
    };
    text::cut(&mut answer, text::LONGEST);
    let out = if cli.json {
        format!("{}\n", text::json(&answer.to_string()))
    } else {
        text::render(&answer)
    };
    let mut stdout = std::io::stdout();
    match stdout
        .write_all(out.as_bytes())
        .and_then(|()| stdout.flush())
    {
        // a reader that stops early (head) is not an error
        Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => {
            return Err(Error(format!(
                "the answer could not be written: {}",
                e.kind()
            )));
        }
        _ => {}
    }
    Ok(match answer["answer"].as_str() {
        Some("candidates" | "cards") => ExitCode::from(2),
        Some("check") if answer["ok"] != true => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    })
}

fn main() -> ExitCode {
    run(Cli::parse()).unwrap_or_else(|e| {
        eprintln!("crmc: {}", text::plain(&e.to_string(), text::LONGEST));
        ExitCode::FAILURE
    })
}
