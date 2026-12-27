// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! How a JMAP source signs in: a stored password, or the person's own sign-in (`cmll::signin`).
//! Only `sign-in` talks to the person; everything else uses the session file or says which command
//! to run.

use crate::error::{Error, Result};
use crate::source::secret;
use crate::text;
use cmll::signin::{Revocation, Session, SignIn, default_path};
use cmll::{Client, Login};
use std::path::{Path, PathBuf};

/// `offline_access` is what providers give a refresh token for; `email` and `profile` are what a
/// server commonly finds the person's account by.
const SCOPES: [&str; 4] = ["openid", "email", "profile", "offline_access"];

/// The settings of a source that signs in at an identity provider.
#[derive(Debug, Clone)]
pub struct Provider {
    pub issuer: String,
    pub client: String,
    /// The session file; else the one the tools share.
    pub session: Option<PathBuf>,
    pub scopes: Option<Vec<String>>,
}

impl Provider {
    fn file(&self) -> cmll::Result<PathBuf> {
        match &self.session {
            Some(path) => Ok(path.clone()),
            None => default_path(),
        }
    }
}

/// What one source connects with.
pub enum Access {
    Password {
        user: String,
        /// `env:NAME` or `file:PATH`.
        password: String,
    },
    Session {
        provider: Provider,
        /// Kept while it holds: it refuses a file that another person has signed in since.
        opened: Option<Box<Session>>,
        /// The login handed out last: the one a refusal is about.
        used: Option<Box<Login>>,
    },
}

/// Whether the server refused the sign-in itself (401). Compared by the sentence, which is all an
/// [`Error`] keeps of the client's.
fn refused(e: &Error) -> bool {
    e.0.contains(&cmll::Error::Unauthorized { status: 401 }.to_string())
}

fn said(e: &cmll::Error) -> Error {
    use cmll::Error as E;
    Error(match e {
        E::NotSignedIn | E::SignInAgain => format!("{e}: run `crmc sign-in`"),
        E::SessionFile(_) => format!(
            "{e}: run `crmc sign-in` (one session file serves the tools that name the same server, issuer and client; others need a `session` of their own)"
        ),
        _ => e.to_string(),
    })
}

impl Access {
    pub fn new(user: Option<&str>, password: Option<&str>, provider: Option<&Provider>) -> Access {
        match provider {
            Some(provider) => Access::Session {
                provider: provider.clone(),
                opened: None,
                used: None,
            },
            // the configuration has seen to it that both are there
            None => Access::Password {
                user: user.unwrap_or_default().to_owned(),
                password: password.unwrap_or_default().to_owned(),
            },
        }
    }

    pub fn is_session(&self) -> bool {
        matches!(self, Access::Session { .. })
    }

    /// The login for now. A sign-in is asked before every question, so that nothing is answered
    /// after `sign-out`, and renewed where its token is about to end.
    pub fn login(&mut self, url: &str) -> Result<Login> {
        match self {
            Access::Password { user, password } => Ok(Login::basic(url, user, secret(password)?)),
            Access::Session {
                provider,
                opened,
                used,
            } => {
                let found = match opened.take() {
                    Some(session) => Ok(session),
                    None => provider
                        .file()
                        .and_then(|path| Session::open(&path, url))
                        .and_then(|s| s.only_for(&provider.issuer, &provider.client))
                        .map(Box::new),
                };
                let session = found.map_err(|e| said(&e))?;
                let login = session.login();
                // one that has ended is forgotten: the next `sign-in` is taken up as a new one
                if !matches!(
                    login,
                    Err(cmll::Error::NotSignedIn | cmll::Error::SignInAgain)
                ) {
                    *opened = Some(session);
                }
                let login = login.map_err(|e| said(&e))?;
                *used = Some(Box::new(login.clone()));
                Ok(login)
            }
        }
    }

    /// After a failure: where the server refused the token of a sign-in, renews it, and says that
    /// the question is worth asking once more.
    pub fn renewed(&mut self, failure: &Error) -> Result<bool> {
        let Access::Session {
            opened: Some(session),
            used: Some(login),
            ..
        } = self
        else {
            return Ok(false);
        };
        if !refused(failure) {
            return Ok(false);
        }
        **login = session.login_after_refusal(login).map_err(|e| said(&e))?;
        Ok(true)
    }

    /// A read only client; a token the server no longer takes is renewed once.
    pub fn client(&mut self, url: &str) -> Result<Client> {
        let connect = |login: &Login| {
            Client::connect(login)
                .map(Client::read_only)
                .map_err(|e| Error(e.to_string()))
        };
        let login = self.login(url)?;
        match connect(&login) {
            Err(e) if self.renewed(&e)? => connect(&self.login(url)?),
            other => other,
        }
    }
}

pub fn sign_in(url: &str, provider: &Provider) -> Result<()> {
    let scopes: Vec<&str> = match &provider.scopes {
        Some(own) => own.iter().map(String::as_str).collect(),
        None => SCOPES.to_vec(),
    };
    let path = provider.file().map_err(|e| said(&e))?;
    let pending = SignIn::new(&provider.issuer, &provider.client, &scopes, url)
        .start(&path)
        .map_err(|e| Error(e.to_string()))?;
    println!(
        "Open {} and enter the code {}",
        text::plain(pending.address(), text::LONGEST),
        text::plain(pending.code(), text::LONGEST)
    );
    pending.wait().map_err(|e| Error(e.to_string()))?;
    println!("Signed in.");
    Ok(())
}

pub fn sign_out(url: &str, session: Option<&Path>) -> Result<()> {
    let path = match session {
        Some(path) => Ok(path.to_owned()),
        None => default_path(),
    };
    let outcome = match path.and_then(|path| Session::open(&path, url)) {
        Err(cmll::Error::NotSignedIn) => {
            println!("Not signed in.");
            return Ok(());
        }
        other => other.and_then(Session::sign_out).map_err(|e| said(&e))?,
    };
    match outcome {
        Revocation::Revoked => println!("Signed out."),
        Revocation::NotOffered => println!(
            "Signed out here. The provider takes no token back: end the session there too, or it holds until it runs out."
        ),
        Revocation::Failed(e) => println!(
            "Signed out here, but the provider did not take the token back ({}): end the session there.",
            text::plain(&e.to_string(), text::LONGEST)
        ),
    }
    Ok(())
}
