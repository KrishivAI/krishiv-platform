// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The reason a check or a listing gives for not reaching a database: a word from a fixed set, never the server's.

use std::fmt;

use crate::error::{ConnectError, sqlstate};

/// Why a task against a customer's database failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// The host name did not resolve.
    DnsFailed,
    /// Nothing accepted the connection.
    TcpRefused,
    /// Nothing answered in time.
    TcpTimeout,
    /// The address is one no connection is made to.
    EgressRefused,
    /// No TLS, or a certificate that is not trusted.
    TlsFailed,
    /// The certificate is for another host name.
    TlsNameMismatch,
    /// The user or the password was not accepted.
    AuthFailed,
    /// The server asked for a sign-in other than SCRAM, or for too few or too many rounds of it.
    AuthMethodRefused,
    /// There is no such database.
    DatabaseMissing,
    /// The role may not do what was asked.
    PermissionDenied,
    /// The connection's own limit of tasks is in use.
    CapBusy,
    /// Another error, by its SQLSTATE.
    ServerError(String),
    /// Whoever ran the task went away.
    WorkerLost,
}

impl Reason {
    fn from_sqlstate(state: &str) -> Self {
        match state {
            "3D000" => Self::DatabaseMissing,
            "42501" => Self::PermissionDenied,
            _ if state.starts_with("28") => Self::AuthFailed,
            _ => Self::ServerError(state.to_owned()),
        }
    }

    /// The reason a failed statement gives: its SQLSTATE's, and nothing else the server said.
    #[must_use]
    pub fn of_query(error: &tokio_postgres::Error) -> Self {
        match error.code() {
            Some(state) => Self::from_sqlstate(&sqlstate(state.code())),
            None => Self::of(&ConnectError::from_session(error)),
        }
    }

    /// The reason a failed or ended connection gives.
    #[must_use]
    pub fn of(error: &ConnectError) -> Self {
        match error {
            ConnectError::MethodRefused(_)
            | ConnectError::TooFewRounds { .. }
            | ConnectError::TooManyRounds { .. } => Self::AuthMethodRefused,
            ConnectError::Server(refusal) => Self::from_sqlstate(refusal.sqlstate()),
            ConnectError::Ended(state) => Self::from_sqlstate(state),
            ConnectError::SignIn => Self::AuthFailed,
            ConnectError::TlsNotOffered | ConnectError::Tls => Self::TlsFailed,
            ConnectError::TlsName => Self::TlsNameMismatch,
            ConnectError::NotLoopback => Self::EgressRefused,
            ConnectError::Timeout => Self::TcpTimeout,
            // protocol_violation
            ConnectError::BrokenMessage | ConnectError::MessageTooLarge { .. } => {
                Self::ServerError("08P01".to_owned())
            }
            // sqlclient_unable_to_establish_sqlconnection, and connection_failure
            ConnectError::Settings(_) => Self::ServerError("08001".to_owned()),
            ConnectError::Lost => Self::ServerError("08006".to_owned()),
        }
    }
}

impl Reason {
    /// The word of the fixed set. [`Self::ServerError`]'s SQLSTATE is not in it.
    #[must_use]
    pub const fn word(&self) -> &'static str {
        match self {
            Self::DnsFailed => "dns_failed",
            Self::TcpRefused => "tcp_refused",
            Self::TcpTimeout => "tcp_timeout",
            Self::EgressRefused => "egress_refused",
            Self::TlsFailed => "tls_failed",
            Self::TlsNameMismatch => "tls_name_mismatch",
            Self::AuthFailed => "auth_failed",
            Self::AuthMethodRefused => "auth_method_refused",
            Self::DatabaseMissing => "database_missing",
            Self::PermissionDenied => "permission_denied",
            Self::CapBusy => "cap_busy",
            Self::ServerError(_) => "server_error",
            Self::WorkerLost => "worker_lost",
        }
    }

    /// The SQLSTATE of a [`Self::ServerError`], when the server sent a well-formed one.
    #[must_use]
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::ServerError(state) if state != "unknown" => Some(state),
            _ => None,
        }
    }
}

impl std::error::Error for Reason {}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ServerError(state) => write!(f, "server_error({state})"),
            _ => f.write_str(self.word()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{Asked, Refusal};

    #[test]
    fn each_failure_has_its_word() {
        let server = |state: &str| ConnectError::Server(Refusal::new(state));
        for (error, word) in [
            (server("28P01"), "auth_failed"),
            (server("3D000"), "database_missing"),
            (server("42501"), "permission_denied"),
            (server("53300"), "server_error(53300)"),
            (
                ConnectError::MethodRefused(Asked::Md5),
                "auth_method_refused",
            ),
            // The password may be right: the server never judged it.
            (
                ConnectError::TooFewRounds {
                    rounds: 4_095,
                    limit: 4_096,
                },
                "auth_method_refused",
            ),
            (
                ConnectError::TooManyRounds {
                    rounds: 100_001,
                    limit: 100_000,
                },
                "auth_method_refused",
            ),
            (ConnectError::SignIn, "auth_failed"),
            (ConnectError::Tls, "tls_failed"),
            (ConnectError::TlsName, "tls_name_mismatch"),
            (ConnectError::Timeout, "tcp_timeout"),
            (ConnectError::Lost, "server_error(08006)"),
        ] {
            assert_eq!(Reason::of(&error).to_string(), word);
        }
    }
    #[test]
    fn a_malformed_state_is_left_out() {
        let of = |state: &str| Reason::of(&ConnectError::Server(Refusal::new(state)));
        assert_eq!(of("53300").sqlstate(), Some("53300"));
        assert_eq!(of("53300").word(), "server_error");
        assert_eq!(of("secret words").word(), "server_error");
        assert_eq!(of("secret words").sqlstate(), None);
        assert_eq!(of("28P01").sqlstate(), None);
    }
}
