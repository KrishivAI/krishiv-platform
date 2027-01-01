// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why a connection was not made. A value is our own words or a checked SQLSTATE; the one text of the server's that is
//! kept, [`Refusal::server_message`], is in no `Display` and no `Debug`.

use std::error::Error as StdError;
use std::fmt;
use std::io;

/// The sign-in a server asked for that is not SCRAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asked {
    /// None at all (`trust`): the server never showed that it knows the password.
    Nothing,
    /// The password itself.
    Cleartext,
    /// An MD5 hash of the password.
    Md5,
    /// Kerberos, GSSAPI or SSPI.
    Kerberos,
    /// A method this client does not know.
    Other(u32),
}

impl fmt::Display for Asked {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nothing => f.write_str("no sign-in at all (trust)"),
            Self::Cleartext => f.write_str("the password in cleartext"),
            Self::Md5 => f.write_str("an MD5 password"),
            Self::Kerberos => f.write_str("Kerberos, GSSAPI or SSPI"),
            Self::Other(code) => write!(f, "sign-in method {code}"),
        }
    }
}

/// The longest server message kept, in characters.
const MAX_MESSAGE: usize = 500;

/// The server's refusal of a connection.
#[derive(Clone, PartialEq, Eq)]
pub struct Refusal {
    sqlstate: String,
    message: Option<String>,
}

impl Refusal {
    /// `message` is kept only for a connection or sign-in error (classes 08 and 28), which name no data.
    pub(crate) fn new(code: &str, message: Option<&str>) -> Self {
        let sqlstate = sqlstate(code);
        let message = message
            .filter(|_| sqlstate.starts_with("08") || sqlstate.starts_with("28"))
            .map(|text| text.chars().take(MAX_MESSAGE).collect());
        Self { sqlstate, message }
    }

    /// The SQLSTATE, or `unknown`.
    #[must_use]
    pub fn sqlstate(&self) -> &str {
        &self.sqlstate
    }

    /// The server's words, for the result of a connection test and nowhere else: never a log or a listing.
    #[must_use]
    pub fn server_message(&self) -> Option<&str> {
        self.message.as_deref()
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sqlstate)
    }
}

impl fmt::Debug for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.sqlstate)
    }
}

/// Why [`fn@crate::connect`] gave no connection, or why its [`crate::Driver`] ended.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    /// The server asked for a sign-in other than SCRAM-SHA-256; nothing was sent to it.
    #[error(
        "the database asked for {0}; only SCRAM-SHA-256 is used: its pg_hba.conf needs a scram-sha-256 line for this user"
    )]
    MethodRefused(Asked),
    /// The server answered with an error; this is its SQLSTATE.
    #[error("the database refused the connection (SQLSTATE {0})")]
    Server(Refusal),
    /// The server ended the session with an error; this is its SQLSTATE.
    #[error("the database ended the connection (SQLSTATE {0})")]
    Ended(String),
    /// The server, or the sign-in it led, did not follow the protocol. The SCRAM signature that shows the server
    /// knows the password is part of it.
    #[error("the database did not complete the sign-in")]
    SignIn,
    /// The server asked for so few rounds of password hashing that the password could be guessed from the answer.
    #[error(
        "the database asks for {rounds} rounds of password hashing; at least {limit} are needed: raise its scram_iterations and set the password again"
    )]
    TooFewRounds {
        /// The rounds the server asked for.
        rounds: u64,
        /// The fewest that are done.
        limit: u64,
    },
    /// The server asked for more rounds of password hashing than are done for it.
    #[error(
        "the database asks for {rounds} rounds of password hashing; the limit is {limit}: lower its scram_iterations and set the password again"
    )]
    TooManyRounds {
        /// The rounds the server asked for.
        rounds: u64,
        /// The limit they passed.
        limit: u64,
    },
    /// A message after the sign-in had a length that no message has, or did not belong there.
    #[error("the database sent a broken message")]
    BrokenMessage,
    /// A message was longer than the limit.
    #[error("the database sent a message of {length} bytes; the limit is {limit}")]
    MessageTooLarge {
        /// The length the server announced.
        length: usize,
        /// The limit it passed.
        limit: usize,
    },
    /// The server speaks no TLS.
    #[error("the database does not offer TLS")]
    TlsNotOffered,
    /// The certificate is for another name.
    #[error("the database's certificate is not for this host name")]
    TlsName,
    /// The handshake failed, or the certificate is not signed by a trusted authority.
    #[error("the TLS connection to the database failed or its certificate is not trusted")]
    Tls,
    /// No TLS was asked for, and the socket's other end is not this machine.
    #[error("a connection without TLS is only made to this machine")]
    NotLoopback,
    /// The settings cannot work; the text says which one.
    #[error("{0}")]
    Settings(&'static str),
    /// The connection was not complete in time.
    #[error("the database did not complete the connection in time")]
    Timeout,
    /// The socket failed or was closed.
    #[error("the connection to the database was lost")]
    Lost,
}

impl ConnectError {
    /// What the driver's error means. Our own errors, from the guard and from TLS, are inside it.
    pub(crate) fn from_driver(error: &tokio_postgres::Error) -> Self {
        if let Some(state) = error.code() {
            let message = error
                .as_db_error()
                .map(tokio_postgres::error::DbError::message);
            return Self::Server(Refusal::new(state.code(), message));
        }
        if error.is_closed() {
            return Self::Lost;
        }
        let Some(source) = error.source() else {
            return Self::SignIn;
        };
        if let Some(ours) = source.downcast_ref::<Self>() {
            return ours.clone();
        }
        match source.downcast_ref::<io::Error>() {
            Some(io) => Self::from_io(io),
            // The driver gives this one case as text only; a test holds the words.
            None if source.to_string() == "server does not support TLS" => Self::TlsNotOffered,
            None => Self::SignIn,
        }
    }

    /// What the driver's error means once the session is up.
    pub(crate) fn from_session(error: &tokio_postgres::Error) -> Self {
        match Self::from_driver(error) {
            Self::Server(refusal) => Self::Ended(refusal.sqlstate),
            Self::SignIn => Self::BrokenMessage,
            other => other,
        }
    }

    fn from_io(error: &io::Error) -> Self {
        let inner = error.get_ref();
        if let Some(ours) = inner.and_then(|inner| inner.downcast_ref::<Self>()) {
            return ours.clone();
        }
        if inner.is_some_and(|inner| inner.is::<rustls::Error>()) {
            return Self::Tls;
        }
        match error.kind() {
            // The driver's words for a SCRAM message, or any other, that is wrong.
            io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData | io::ErrorKind::Other => {
                Self::SignIn
            }
            _ => Self::Lost,
        }
    }
}

impl From<ConnectError> for io::Error {
    fn from(error: ConnectError) -> Self {
        Self::new(io::ErrorKind::PermissionDenied, error)
    }
}

/// The server's code when it has the form of one, and `unknown` otherwise: the server chooses these bytes.
pub(crate) fn sqlstate(code: &str) -> String {
    let well_formed = code.len() == 5
        && code
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase());
    if well_formed { code } else { "unknown" }.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_well_formed_sqlstate_is_kept() {
        assert_eq!(sqlstate("28P01"), "28P01");
        for bad in ["", "28p01", "28P011", "a@b.c", "28P0\n"] {
            assert_eq!(sqlstate(bad), "unknown", "{bad:?}");
        }
    }

    #[test]
    fn a_message_is_kept_only_for_classes_08_and_28_and_never_shown() {
        for (code, kept) in [
            ("28P01", true),
            ("08P01", true),
            ("23505", false),
            ("42501", false),
        ] {
            let refusal = Refusal::new(code, Some("a@b.c"));
            assert_eq!(refusal.server_message().is_some(), kept, "{code}");
            let shown = format!("{:?} {}", refusal, ConnectError::Server(refusal.clone()));
            assert!(!shown.contains("a@b.c"), "{shown}");
        }
    }

    #[test]
    fn a_refusal_names_the_method() {
        for (asked, words) in [
            (Asked::Nothing, "trust"),
            (Asked::Cleartext, "cleartext"),
            (Asked::Md5, "MD5"),
            (Asked::Kerberos, "GSSAPI"),
            (Asked::Other(99), "99"),
        ] {
            let text = ConnectError::MethodRefused(asked).to_string();
            assert!(text.contains(words), "{text}");
            assert!(text.contains("scram-sha-256"), "{text}");
        }
    }
}
