// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! An organization's mail server and the checks of its settings, which run when they are saved and again before a
//! mail is sent (the operator's list of hosts may have changed since).

use krishiv_platform_outbound::resolve::is_host;
use krishiv_platform_types::Secret;
use lettre::Address;
use serde::{Deserialize, Serialize};

/// The ports a mail server may have: the relay, submission and implicit TLS ports, and the common alternative. Any
/// other would make this a way to try the ports of a host.
pub const PORTS: [u16; 4] = [25, 465, 587, 2525];

/// The most bytes of a host, a user name or an address.
const MAX_BYTES: usize = 320;
/// The most bytes of a password.
const MAX_PASSWORD_BYTES: usize = 1024;
/// The most characters of the sender's name.
const MAX_NAME_CHARS: usize = 200;

/// How the connection is protected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Encryption {
    /// TLS from the first byte (port 465).
    Tls,
    /// STARTTLS, required: a server that does not offer it is a failure.
    Starttls,
    /// Clear text, only for a host the operator named, and never with a password.
    None,
}

impl Encryption {
    /// The word the API and the store use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tls => "tls",
            Self::Starttls => "starttls",
            Self::None => "none",
        }
    }

    /// The encryption of a stored word.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        [Self::Tls, Self::Starttls, Self::None]
            .into_iter()
            .find(|e| e.as_str() == text)
    }
}

/// A mail server and who the mail comes from.
#[derive(Debug, Clone)]
pub struct Server {
    /// The host: a name, or an IP address.
    pub host: String,
    /// The port, one of [`PORTS`].
    pub port: u16,
    /// How the connection is protected.
    pub encryption: Encryption,
    /// The user name and the password to sign in with; `None` for a server that asks for none.
    pub login: Option<(String, Secret)>,
    /// The address the mail comes from.
    pub from_address: String,
    /// The name shown with it; empty for none.
    pub from_name: String,
}

/// A setting that is not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// The setting's name in the API.
    pub field: &'static str,
    /// What is wrong, as a sentence part.
    pub problem: String,
}

impl Server {
    /// Everything wrong with these settings; `clear_text` says whether the operator lets this host be reached in
    /// clear text ([`crate::Sender::clear_text_allowed`]).
    #[must_use]
    pub fn problems(&self, clear_text: bool) -> Vec<Problem> {
        let mut found = Vec::new();
        let mut wrong = |field, problem: &str| {
            found.push(Problem {
                field,
                problem: problem.to_owned(),
            });
        };
        let one_line = |text: &str| !text.chars().any(char::is_control);
        if self.host.is_empty()
            || self.host.len() > MAX_BYTES
            || self
                .host
                .chars()
                .any(|c| c.is_control() || c.is_whitespace() || "/@?#\\".contains(c))
            || !is_host(&self.host)
        {
            wrong(
                "host",
                "must be a host name or an IP address, an IPv6 one in brackets",
            );
        }
        if !PORTS.contains(&self.port) {
            wrong("port", "must be 25, 465, 587 or 2525");
        }
        if self.encryption == Encryption::None {
            if self.login.is_some() {
                wrong(
                    "encryption",
                    "must be tls or starttls when a user name is set",
                );
            } else if !clear_text {
                wrong(
                    "encryption",
                    "may be none only for a host that the operator allows as a private host",
                );
            }
        }
        if let Some((user, password)) = &self.login {
            if user.is_empty() || user.len() > MAX_BYTES || !one_line(user) {
                wrong(
                    "username",
                    "must be 1 to 320 bytes, with no control characters",
                );
            }
            let password = password.expose();
            if password.is_empty() || password.len() > MAX_PASSWORD_BYTES || !one_line(password) {
                wrong(
                    "password",
                    "must be 1 to 1024 bytes, with no control characters",
                );
            }
        }
        if self.from_address.len() > MAX_BYTES
            || !self.from_address.is_ascii()
            || self.from_address.parse::<Address>().is_err()
        {
            wrong("from_address", "must be an email address");
        }
        if self.from_name.chars().count() > MAX_NAME_CHARS || !one_line(&self.from_name) {
            wrong(
                "from_name",
                "must be at most 200 characters, with no control characters",
            );
        }
        found
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            host: "mail.example".to_owned(),
            port: 587,
            encryption: Encryption::Starttls,
            login: Some(("robot".to_owned(), Secret::new("pass-word"))),
            from_address: "data@example.com".to_owned(),
            from_name: "Data team".to_owned(),
        }
    }

    fn fields(server: &Server, clear_text: bool) -> Vec<&'static str> {
        server
            .problems(clear_text)
            .into_iter()
            .map(|p| p.field)
            .collect()
    }

    #[test]
    fn each_setting_is_checked() {
        assert!(fields(&server(), false).is_empty());
        for host in [
            "",
            "a b",
            "https://mail.example",
            "u@mail.example",
            "a\r\nb",
            "[",
            "::1",
        ] {
            let wrong = Server {
                host: host.to_owned(),
                ..server()
            };
            assert_eq!(fields(&wrong, false), ["host"], "{host:?}");
        }
        for host in ["192.0.2.1", "[2001:db8::1]", "mail.example."] {
            let fine = Server {
                host: host.to_owned(),
                ..server()
            };
            assert!(fields(&fine, false).is_empty(), "{host:?}");
        }
        for port in [0, 22, 80, 5432] {
            assert_eq!(fields(&Server { port, ..server() }, false), ["port"]);
        }
        for (user, password, field) in [
            ("", "p", "username"),
            ("a\nb", "p", "username"),
            ("a", "", "password"),
            ("a", "p\r\nQUIT", "password"),
        ] {
            let wrong = Server {
                login: Some((user.to_owned(), Secret::new(password))),
                ..server()
            };
            assert_eq!(fields(&wrong, false), [field]);
        }
        for from in ["", "data", "a@b@c", "x@example.com\r\nBcc: y@example.com"] {
            let wrong = Server {
                from_address: from.to_owned(),
                ..server()
            };
            assert_eq!(fields(&wrong, false), ["from_address"], "{from:?}");
        }
        let wrong = Server {
            from_name: "Data\r\nBcc: y@example.com".to_owned(),
            ..server()
        };
        assert_eq!(fields(&wrong, false), ["from_name"]);
    }

    #[test]
    fn clear_text_needs_a_named_host_and_no_password() {
        let clear = Server {
            encryption: Encryption::None,
            login: None,
            ..server()
        };
        assert_eq!(fields(&clear, false), ["encryption"]);
        assert!(fields(&clear, true).is_empty());
        let with_password = Server {
            encryption: Encryption::None,
            ..server()
        };
        assert_eq!(fields(&with_password, true), ["encryption"]);
    }

    #[test]
    fn the_words_of_the_encryptions_read_back() {
        for e in [Encryption::Tls, Encryption::Starttls, Encryption::None] {
            assert_eq!(Encryption::parse(e.as_str()), Some(e));
        }
        assert_eq!(Encryption::parse("ssl"), None);
        assert!(!format!("{:?}", server()).contains("pass-word"));
    }
}
