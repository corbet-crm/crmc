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
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    /// The name of the source, for the advice to name it.
    pub source: String,
    /// The configuration this source is in, as a full path: the advice names it, as without it
    /// the command may read another one.
    pub config: PathBuf,
    /// Whether the question at hand has had its one renewal after a refusal. All sources of one
    /// session file share it (see `config`), and so do the mail and the address book of a source,
    /// which connect on their own.
    pub renewed: Arc<AtomicBool>,
}

impl Provider {
    /// The command that signs in for this very source.
    fn command(&self) -> String {
        let config = shell_word(&self.config);
        let source = shell_word(Path::new(&self.source));
        // `=`: a name that begins with a dash would else be taken for an option
        format!("crmc sign-in --config {config} --source={source}")
    }

    pub fn file(&self) -> cmll::Result<PathBuf> {
        match &self.session {
            Some(path) => Ok(path.clone()),
            None => default_path(),
        }
    }
}

/// A path or a name as one word of a command to copy into a shell: bare where that is safe, else
/// quoted. Control characters are written as escapes (`$'...'`), so that none reaches a terminal.
fn shell_word(word: &Path) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+=:@,%".contains(c);
    match word.to_str() {
        Some(text) if !text.is_empty() && text.chars().all(plain) => text.to_owned(),
        Some(text) if !text.chars().any(char::is_control) => {
            format!("'{}'", text.replace('\'', r"'\''"))
        }
        _ => {
            let mut quoted = String::from("$'");
            let escape = |quoted: &mut String, bytes: &[u8]| {
                for byte in bytes {
                    let _ = write!(quoted, "\\x{byte:02x}");
                }
            };
            for chunk in word.as_os_str().as_encoded_bytes().utf8_chunks() {
                for c in chunk.valid().chars() {
                    match c {
                        '\\' | '\'' => quoted.extend(['\\', c]),
                        c if c.is_control() => {
                            escape(&mut quoted, c.encode_utf8(&mut [0; 4]).as_bytes())
                        }
                        c => quoted.push(c),
                    }
                }
                escape(&mut quoted, chunk.invalid());
            }
            quoted.push('\'');
            quoted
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
        provider: Box<Provider>,
        /// Kept while it holds: it refuses a file that another person has signed in since.
        opened: Option<Box<Session>>,
        /// The login handed out last: the one a refusal is about.
        used: Option<Box<Login>>,
        /// Whether that login was taken before the question's renewal: another source of the same
        /// session file may have renewed since, and then its token is the one to use.
        older: bool,
        /// What a renewal after a refusal gave: the next connection is made with exactly this.
        next: Option<Box<Login>>,
    },
}

/// Whether the server refused the sign-in itself (401). Compared by the sentence, which is all an
/// [`Error`] keeps of the client's.
fn refused(e: &Error) -> bool {
    e.0.contains(&cmll::Error::Unauthorized { status: 401 }.to_string())
}

fn said(e: &cmll::Error, provider: &Provider) -> Error {
    use cmll::Error as E;
    let command = provider.command();
    Error(match e {
        E::NotSignedIn | E::SignInAgain => format!("{e}: run `{command}`"),
        E::SessionFile(_) => format!(
            "{e}: run `{command}` (one session file serves the tools that name the same server, issuer and client; others need a `session` of their own)"
        ),
        _ => e.to_string(),
    })
}

impl Access {
    pub fn new(user: Option<&str>, password: Option<&str>, provider: Option<&Provider>) -> Access {
        match provider {
            Some(provider) => Access::Session {
                provider: Box::new(provider.clone()),
                opened: None,
                used: None,
                older: false,
                next: None,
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
                older,
                next,
            } => {
                if let Some(login) = next.take() {
                    return Ok(*login);
                }
                let found = match opened.take() {
                    Some(session) => Ok(session),
                    None => provider
                        .file()
                        .and_then(|path| Session::open(&path, url))
                        .and_then(|s| s.only_for(&provider.issuer, &provider.client))
                        .map(Box::new),
                };
                let session = found.map_err(|e| said(&e, provider))?;
                let login = session.login();
                // one that has ended is forgotten: the next `sign-in` is taken up as a new one
                if !matches!(
                    login,
                    Err(cmll::Error::NotSignedIn | cmll::Error::SignInAgain)
                ) {
                    *opened = Some(session);
                }
                let login = login.map_err(|e| said(&e, provider))?;
                *used = Some(Box::new(login.clone()));
                *older = !provider.renewed.load(Ordering::Relaxed);
                Ok(login)
            }
        }
    }

    /// After a failure: where the server refused the token of a sign-in, renews it, and says that
    /// the question is worth asking once more. Once for each question and session file: a source
    /// whose token another one has renewed meanwhile takes that one, and a server that refuses the
    /// new token too gets no further one.
    pub fn renewed(&mut self, failure: &Error) -> Result<bool> {
        let Access::Session {
            provider,
            opened,
            used: Some(login),
            older,
            next,
        } = self
        else {
            return Ok(false);
        };
        let done = provider.renewed.load(Ordering::Relaxed);
        if !refused(failure) || done && !*older {
            return Ok(false);
        }
        let Some(session) = opened.as_ref() else {
            return Ok(false);
        };
        provider.renewed.store(true, Ordering::Relaxed);
        *older = false;
        let fresh = if done {
            // what the other source renewed is in the session file
            session.login()
        } else {
            session.login_after_refusal(login)
        };
        // as in `login`: one that has ended is forgotten
        if matches!(
            fresh,
            Err(cmll::Error::NotSignedIn | cmll::Error::SignInAgain)
        ) {
            *opened = None;
        }
        let fresh = fresh.map_err(|e| said(&e, provider))?;
        **login = fresh.clone();
        *next = Some(Box::new(fresh));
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
    let path = provider.file().map_err(|e| said(&e, provider))?;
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

pub fn sign_out(url: &str, provider: &Provider) -> Result<()> {
    let open = provider.file().and_then(|path| Session::open(&path, url));
    let session = match open {
        Err(cmll::Error::NotSignedIn) => {
            println!("Not signed in.");
            return Ok(());
        }
        other => other.map_err(|e| said(&e, provider))?,
    };
    // The file may be shared: the session of another program is not this one's to end.
    let Ok(session) = session.only_for(&provider.issuer, &provider.client) else {
        return crate::error::error(
            "that session file is signed in for another issuer or client than this source's, so it is left as it is",
        );
    };
    let outcome = session.sign_out().map_err(|e| said(&e, provider))?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_of_the_advice_is_one_word_and_holds_no_control_character() {
        use std::os::unix::ffi::OsStrExt as _;
        assert_eq!(shell_word(Path::new("/a/crmc.toml")), "/a/crmc.toml");
        for odd in [
            "/a b/it's $HOME `x`.toml".as_bytes(),
            b"",
            b"a\nb\x1b[31m'\\\xc2\x9b\xff",
        ] {
            let word = shell_word(Path::new(std::ffi::OsStr::from_bytes(odd)));
            assert!(!word.chars().any(char::is_control), "{word:?}");
            // `$'...'` is what bash reads; not every `sh` does
            let out = std::process::Command::new("bash")
                .args(["-c", &format!("printf %s {word}")])
                .output()
                .unwrap();
            assert_eq!(out.stdout, odd, "{word}");
        }
    }
}
