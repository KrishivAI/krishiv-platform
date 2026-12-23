// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! When a compute's member may run customer code (security row C-6, "When a compute may run customer code").
//!
//! Customer code is a Python UDF, an artifact, or anything else the engine's Python runtime runs for a person.
//! [`customer_code`] is the one check that allows it, and nothing else decides. It allows customer code only when
//! all three hold for the member:
//!
//! 1. its stored act-as path (`compute_members.act_as_path`) is [`ActAsPath::Statement`]: on the
//!    [`ActAsPath::MemberToken`] path, code that reads the member's token could name anyone with an open statement
//!    on the member;
//! 2. the engine's Python sandbox is on, and has no network route to the compute-internal listener, whose token
//!    route takes callers without a bearer token;
//! 3. it runs as its own OS user, not `platformd`'s (security row B-L1): the backend's
//!    `separates_customer_code`.
//!
//! The callers are the places customer code is enabled: UDF upload, artifact upload, and the engine setting that
//! turns the Python runtime on. No released engine has the sandbox yet, so no member answers
//! [`PythonSandbox::Walled`] and 0.2 enables customer code on no compute.

use std::fmt;

use crate::ParseError;

/// `compute_members.act_as_path`: how the member's catalog calls name the person they act for. Fixed at the
/// member's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActAsPath {
    /// The member's own token and `x-krishiv-act-as-user`: rows from before the column, and members whose engine
    /// cannot send a statement's assertion.
    MemberToken,
    /// A statement token per statement, exchanged from a signed assertion.
    Statement,
}

impl std::str::FromStr for ActAsPath {
    type Err = ParseError;

    fn from_str(word: &str) -> Result<Self, Self::Err> {
        Self::parse(word)
    }
}

impl ActAsPath {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MemberToken => "member_token",
            Self::Statement => "statement",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        [Self::MemberToken, Self::Statement]
            .into_iter()
            .find(|p| p.as_str() == word)
            .ok_or_else(|| ParseError::new("act_as_path", word))
    }
}

/// The engine's Python sandbox on the member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonSandbox {
    /// No sandbox: Python code runs with the engine's own rights.
    Off,
    /// A sandbox whose network reaches the compute-internal listener.
    ReachesListener,
    /// A sandbox with no network route to the compute-internal listener.
    Walled,
}

/// What [`customer_code`] reads of one member.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Member {
    /// Its stored act-as path.
    pub path: ActAsPath,
    /// Its engine's Python sandbox.
    pub python_sandbox: PythonSandbox,
    /// The backend's `separates_customer_code`: the member runs as its own OS user.
    pub separates_customer_code: bool,
}

/// Why a member may not run customer code: the first condition that fails, in the order of the module's list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustomerCodeRefusal {
    /// The member is on the [`ActAsPath::MemberToken`] path.
    MemberTokenPath,
    /// The engine's Python sandbox is off.
    NoSandbox,
    /// The sandbox's network reaches the compute-internal listener.
    SandboxReachesListener,
    /// The member runs as `platformd`'s OS user.
    SharedOsUser,
}

impl fmt::Display for CustomerCodeRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MemberTokenPath => {
                "the compute's member acts for people with its own token; customer code needs statement tokens"
            }
            Self::NoSandbox => "the compute's engine runs Python without a sandbox",
            Self::SandboxReachesListener => {
                "the compute's Python sandbox can reach the compute-internal listener"
            }
            Self::SharedOsUser => "the compute's member runs as the platform's own OS user",
        })
    }
}

impl std::error::Error for CustomerCodeRefusal {}

/// Whether `member` may run customer code: `Ok` only when all three conditions of the module hold.
///
/// # Errors
/// The first condition that fails.
pub const fn customer_code(member: &Member) -> Result<(), CustomerCodeRefusal> {
    if !matches!(member.path, ActAsPath::Statement) {
        return Err(CustomerCodeRefusal::MemberTokenPath);
    }
    match member.python_sandbox {
        PythonSandbox::Off => return Err(CustomerCodeRefusal::NoSandbox),
        PythonSandbox::ReachesListener => return Err(CustomerCodeRefusal::SandboxReachesListener),
        PythonSandbox::Walled => {}
    }
    if !member.separates_customer_code {
        return Err(CustomerCodeRefusal::SharedOsUser);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{ActAsPath, CustomerCodeRefusal, Member, PythonSandbox, customer_code};

    const ALLOWED: Member = Member {
        path: ActAsPath::Statement,
        python_sandbox: PythonSandbox::Walled,
        separates_customer_code: true,
    };

    #[test]
    fn all_three_conditions_allow_customer_code() {
        assert_eq!(customer_code(&ALLOWED), Ok(()));
    }

    #[test]
    fn the_member_token_path_refuses_it() {
        let member = Member {
            path: ActAsPath::MemberToken,
            ..ALLOWED
        };
        assert_eq!(
            customer_code(&member),
            Err(CustomerCodeRefusal::MemberTokenPath)
        );
    }

    #[test]
    fn no_sandbox_refuses_it() {
        let member = Member {
            python_sandbox: PythonSandbox::Off,
            ..ALLOWED
        };
        assert_eq!(customer_code(&member), Err(CustomerCodeRefusal::NoSandbox));
    }

    #[test]
    fn a_sandbox_that_reaches_the_listener_refuses_it() {
        let member = Member {
            python_sandbox: PythonSandbox::ReachesListener,
            ..ALLOWED
        };
        assert_eq!(
            customer_code(&member),
            Err(CustomerCodeRefusal::SandboxReachesListener)
        );
    }

    #[test]
    fn the_platforms_own_os_user_refuses_it() {
        let member = Member {
            separates_customer_code: false,
            ..ALLOWED
        };
        assert_eq!(
            customer_code(&member),
            Err(CustomerCodeRefusal::SharedOsUser)
        );
    }

    #[test]
    fn the_first_failing_condition_is_named() {
        let member = Member {
            path: ActAsPath::MemberToken,
            python_sandbox: PythonSandbox::Off,
            separates_customer_code: false,
        };
        assert_eq!(
            customer_code(&member),
            Err(CustomerCodeRefusal::MemberTokenPath)
        );
        let messages = [
            CustomerCodeRefusal::MemberTokenPath,
            CustomerCodeRefusal::NoSandbox,
            CustomerCodeRefusal::SandboxReachesListener,
            CustomerCodeRefusal::SharedOsUser,
        ]
        .map(|r| r.to_string());
        assert!(messages.iter().all(|m| m.starts_with("the compute's")));
    }

    #[test]
    fn the_path_round_trips_its_stored_word() {
        for path in [ActAsPath::MemberToken, ActAsPath::Statement] {
            assert_eq!(ActAsPath::parse(path.as_str()), Ok(path));
        }
        assert_eq!(
            ActAsPath::parse("token").map_err(|e| e.to_string()),
            Err("unknown act_as_path: \"token\"".to_owned())
        );
    }
}
