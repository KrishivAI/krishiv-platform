// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! May work run as a principal ([`RunAs`])? A module that keeps work for later (a job) asks three times: when the work
//! is saved, each time it is dispatched, and while it runs. Module crates do not depend on each other, so the trait is
//! here, the access module implements it and `platformd` hands it to the modules that ask.
//!
//! **At a save** the principal is the caller, or an active service principal of the organization on which the caller
//! holds `USE`. Every save that changes what runs asks, for the caller of that save: else someone who may edit the
//! work, and may not use the service principal, could put their own statements under its rights.
//!
//! **At a dispatch** the principal is active and may `RUN` on the chosen compute, and the principal that last set what
//! runs still may use it: it is active and holds `USE`, or is the principal itself. A person, as either of the two,
//! must still be a member of the workspace: a grant may outlive the membership. Work whose last editor lost that
//! right does not run until someone who holds it saves the work again.
//!
//! **While it runs** ([`RunAs::still`]) the principal keeps its right: each renewal of a token or of a lease asks, so
//! a lost right ends the work also when the event that says so is late. [`RunAsRefused::Store`] is no refusal: a
//! database that cannot be asked means no new token and another try, and the token's own end is the limit.
//!
//! **A service principal as caller** (a deploy from CI) may name itself, and needs no `USE` on itself. **An agent, and
//! any principal another one manages (`managed_by`), is refused,** as caller and as the principal.
//!
//! **One refusal.** An unknown, hidden, deactivated or not usable principal, a person other than the caller, a team
//! and an agent are all [`RunAsRefused::NotAllowed`], and the caller is told the same for each, so the answer does
//! not say whether a principal exists. The reason word is for the audit record only.

use std::pin::Pin;

use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

/// The future of a [`RunAs`] question.
pub type RunAsFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, RunAsRefused>> + Send + 'a>>;

/// What kind of principal the work runs as, read from the principal and never from "it is the caller": a service
/// principal that names itself is a [`ServicePrincipal`](RunAsKind::ServicePrincipal). A schedule may need one kind
/// and not the other, which the asking module decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunAsKind {
    /// A person: at a save always the caller, since nobody may name another person.
    Person,
    /// A service principal: the caller, or one the caller holds `USE` on.
    ServicePrincipal,
}

/// Why work may not run as a principal, or why that is not known.
#[derive(Debug, thiserror::Error)]
pub enum RunAsRefused {
    /// It may not. The word names the reason for the audit record; it never goes into an answer.
    #[error("the work may not run as this principal")]
    NotAllowed(&'static str),
    /// The store did not answer, so nothing is allowed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// The run-as decision (see the module doc). Each question is asked in the caller's own transaction.
pub trait RunAs: Send + Sync {
    /// May `caller` have work run as `principal`? Holds the principal's row until the transaction ends, so a delete
    /// of it waits, or is refused.
    fn at_save<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: Uuid,
        principal: Uuid,
    ) -> RunAsFuture<'a, RunAsKind>;

    /// May work that `set_by` last set run as `principal` on `compute` now?
    fn at_dispatch<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        set_by: Uuid,
        principal: Uuid,
        compute: Uuid,
    ) -> RunAsFuture<'a, ()>;

    /// May work that runs as `principal` go on? The principal is active, a person is still a member of the workspace,
    /// and it may `RUN` on `compute` (`None` for work that runs on none, a Git operation: only the state and the
    /// membership are asked). Who set the work is not asked: that is decided for each dispatch.
    fn still<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        principal: Uuid,
        compute: Option<Uuid>,
    ) -> RunAsFuture<'a, ()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The modules hold it as a shared trait object.
    #[test]
    fn it_is_held_as_a_trait_object() {
        const fn shared<T: Send + Sync + ?Sized>() {}
        shared::<dyn RunAs>();
    }

    /// The text of a refusal never holds the reason word: it is for the audit record.
    #[test]
    fn a_refusal_does_not_say_its_reason() {
        for reason in ["unknown", "hidden", "deactivated", "no_use"] {
            let text = RunAsRefused::NotAllowed(reason).to_string();
            assert!(!text.contains(reason), "{text}");
        }
    }
}
