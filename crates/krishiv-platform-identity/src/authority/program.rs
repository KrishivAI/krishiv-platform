// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A program certificate of `platformd`'s as it is held and presented: renewed when due, and one type per role.

use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

use super::{
    Authority, AuthorityError, Issued, PROGRAM_RENEW_LEFT, ROLE_MANAGER, ROLE_PLATFORM_MCP,
    ROLE_STATEMENTS, not_after,
};

/// How a certificate for a role is issued: [`Authority::issue_program`] or [`Authority::issue_dataplane`].
type Issue = fn(&Authority, &str, SystemTime) -> Result<Issued, AuthorityError>;

/// `platformd`'s current program certificate for one role, renewed at the first read with less than
/// [`PROGRAM_RENEW_LEFT`] left. A renewed pair is presented from the next channel on. Every holder shares one, so an
/// authority with renewed issuing certificates reaches them all through [`ProgramCertificate::adopt`].
pub struct ProgramCertificate {
    role: String,
    issue: Issue,
    current: RwLock<Current>,
}

/// The authority and the pair it issued, changed together.
struct Current {
    authority: Arc<Authority>,
    issued: Issued,
}

impl std::fmt::Debug for ProgramCertificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgramCertificate")
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

impl ProgramCertificate {
    /// The first certificate for `role`, issued now.
    ///
    /// # Errors
    /// As [`Authority::issue_program`].
    pub fn new(
        authority: Arc<Authority>,
        role: &str,
        now: SystemTime,
    ) -> Result<Self, AuthorityError> {
        Self::issued_by(Authority::issue_program, authority, role, now)
    }

    fn issued_by(
        issue: Issue,
        authority: Arc<Authority>,
        role: &str,
        now: SystemTime,
    ) -> Result<Self, AuthorityError> {
        let issued = issue(&authority, role, now)?;
        Ok(Self {
            role: role.to_owned(),
            issue,
            current: RwLock::new(Current { authority, issued }),
        })
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Current> {
        self.current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Current> {
        self.current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The authority as of now; a later call may give a renewed one.
    #[must_use]
    pub fn authority(&self) -> Arc<Authority> {
        Arc::clone(&self.read().authority)
    }

    /// Takes `authority` (the same install's, its issuing certificates renewed) and a pair issued from it, for this
    /// and every later read. On an error the held authority and pair stay. Does not check that the root is the same:
    /// the caller compares it with the install's.
    ///
    /// # Errors
    /// As [`Authority::issue_program`].
    pub fn adopt(&self, authority: Arc<Authority>, now: SystemTime) -> Result<(), AuthorityError> {
        let issued = (self.issue)(&authority, &self.role, now)?;
        *self.write() = Current { authority, issued };
        Ok(())
    }

    /// The pair to present at `now`, renewed first when due. A failed renewal keeps the current pair while it is
    /// still valid (for up to [`PROGRAM_RENEW_LEFT`]) and is tried again at the next read.
    ///
    /// # Errors
    /// The renewal's [`AuthorityError`] once the current pair is past its `notAfter`.
    pub fn current(&self, now: SystemTime) -> Result<Issued, AuthorityError> {
        // A leaf already cut to its issuer's `notAfter` is not due while it is still valid: a new one would end at
        // the same time, so the issuer's last hours would issue a key at every read. Once it has ended it is due, and
        // the renewal's error (the issuer has ended too) is the answer.
        let due = |held: &Current| {
            let issued = &held.issued;
            issued
                .not_after
                .duration_since(now)
                .map_or(true, |left| left < PROGRAM_RENEW_LEFT)
                && (now > issued.not_after
                    || issued.not_after + Duration::from_secs(1)
                        < not_after(&held.authority.program.cert))
        };
        {
            let read = self.read();
            if !due(&read) {
                return Ok(read.issued.clone());
            }
        }
        let mut write = self.write();
        if due(&write) {
            match (self.issue)(&write.authority, &self.role, now) {
                Ok(fresh) => write.issued = fresh,
                Err(e) if now > write.issued.not_after => return Err(e),
                Err(_) => {}
            }
        }
        Ok(write.issued.clone())
    }
}

/// A [`ProgramCertificate`] of one fixed role, as a type of its own: a caller that takes one cannot be given the other,
/// and neither turns into the certificate without a role.
macro_rules! role_certificate {
    ($(#[$doc:meta])* $name:ident, $role:ident, $issue:ident) => {
        $(#[$doc])*
        #[derive(Debug)]
        pub struct $name(ProgramCertificate);

        impl $name {
            /// The first certificate, issued now.
            ///
            /// # Errors
            /// As [`Authority::issue_program`].
            pub fn new(authority: Arc<Authority>, now: SystemTime) -> Result<Self, AuthorityError> {
                ProgramCertificate::issued_by(Authority::$issue, authority, $role, now).map(Self)
            }

            /// As [`ProgramCertificate::authority`].
            #[must_use]
            pub fn authority(&self) -> Arc<Authority> {
                self.0.authority()
            }

            /// As [`ProgramCertificate::current`].
            ///
            /// # Errors
            /// As [`ProgramCertificate::current`].
            pub fn current(&self, now: SystemTime) -> Result<Issued, AuthorityError> {
                self.0.current(now)
            }

            /// As [`ProgramCertificate::adopt`]. For the authority's renewal only: whoever holds the certificate to
            /// present it calls [`Self::current`].
            ///
            /// # Errors
            /// As [`ProgramCertificate::adopt`].
            pub fn adopt(
                &self,
                authority: Arc<Authority>,
                now: SystemTime,
            ) -> Result<(), AuthorityError> {
                self.0.adopt(authority, now)
            }
        }
    };
}

role_certificate!(
    /// The certificate that runs statements for users ([`ROLE_STATEMENTS`]).
    StatementsCertificate,
    ROLE_STATEMENTS,
    issue_program
);
role_certificate!(
    /// The certificate that manages members on their admin service ([`ROLE_MANAGER`]).
    ManagerCertificate,
    ROLE_MANAGER,
    issue_program
);
role_certificate!(
    /// The data plane's certificate that runs the MCP data tools on a member ([`ROLE_PLATFORM_MCP`]): the member
    /// asks `platformd` about each of its sessions.
    McpCertificate,
    ROLE_PLATFORM_MCP,
    issue_dataplane
);
