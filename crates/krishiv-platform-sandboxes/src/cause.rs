// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a failure was, in the words a log line may hold: which kind of failure, and of a text another program made
//! only its length.

use krishiv_platform_sandbox_backend::SandboxError;
use krishiv_platform_types::log::Cause;

use crate::seams::{AgentError, IdentityError};

/// What a backend's failure was.
pub(crate) fn of_backend(error: &SandboxError) -> Cause {
    match error {
        SandboxError::Invalid { reason } => {
            Cause::new("backend: cannot run it, ").length_of(reason)
        }
        SandboxError::SpecMismatch(_) => Cause::new("backend: the id exists with another spec"),
        SandboxError::LimitReached { setting } => {
            Cause::new("backend: a limit is reached, ").plain(setting)
        }
        SandboxError::NotFound => Cause::new("backend: no such sandbox"),
        SandboxError::NotSupported { operation, .. } => {
            Cause::new("backend: does not support ").words(operation)
        }
        SandboxError::ForeignRef { reason } => {
            Cause::new("backend: the reference is not its own, ").length_of(reason)
        }
        SandboxError::Unavailable { reason } => {
            Cause::new("backend: unavailable, ").length_of(reason)
        }
        SandboxError::HostUnreachable { reason } => {
            Cause::new("backend: a sandbox does not reach this machine, ").length_of(reason)
        }
    }
}

/// What an agent's failure was.
pub(crate) fn of_agent(error: &AgentError) -> Cause {
    match error {
        AgentError::NotAllowed => Cause::new("agent: does not take the credential"),
        AgentError::Unavailable(text) => Cause::new("agent: does not answer, ").length_of(text),
    }
}

/// Why there are no identity files.
pub(crate) fn of_identity(error: &IdentityError) -> Cause {
    match error {
        IdentityError::Refused => Cause::new("identity: the owner's access has ended"),
        IdentityError::Unavailable(text) => Cause::new("identity: not available, ").length_of(text),
    }
}
