// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! `crmc`: who the owner's people are and when there was last contact. It only reads.

#![forbid(unsafe_code)]

mod answer;
mod config;
mod error;
mod mcp;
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
    /// Serve the same questions over MCP on standard input and output.
    Mcp,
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
    let mut crm = Crm::new(config::Config::read(&path)?, now)?;
    let answer = match cli.command {
        Command::People(q) => crm.people(&q)?,
        Command::Person { who, subjects } => crm.person(&who, subjects)?,
        Command::Orgs => crm.orgs()?,
        Command::Duplicates => crm.duplicates()?,
        Command::Check => crm.check(),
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
    let out = if cli.json {
        format!("{answer}\n")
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
        Some("candidates") => ExitCode::from(2),
        Some("check") if answer["ok"] != true => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    })
}

fn main() -> ExitCode {
    run(Cli::parse()).unwrap_or_else(|e| {
        eprintln!("crmc: {e}");
        ExitCode::FAILURE
    })
}
