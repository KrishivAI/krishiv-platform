// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who may end an agent's suspension. An agent has at most one open suspension; a later one changes it and never adds
//! a second.

use serde::{Deserialize, Serialize};

/// As whom somebody suspends or resumes an agent. An organization admin who also owns it acts as an admin.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// Its owner, or the platform because the owner left.
    Owner,
    /// An organization admin.
    OrgAdmin,
}

impl Standing {
    /// The word the API, the database and the audit record use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::OrgAdmin => "org_admin",
        }
    }
}

/// Why an agent stays suspended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResumeRefused {
    /// The owner asked, and an admin holds the suspension.
    #[error(
        "an organization admin suspended this agent, so only an organization admin can resume it"
    )]
    ByAdmin,
    /// Nobody answers for it now.
    #[error(
        "the agent's owner is deactivated or is a team without members; transfer the agent first"
    )]
    NoOwner,
}

/// Whose suspension is open after somebody suspends: an admin takes over an owner's, an owner never an admin's.
#[must_use]
pub fn held_by(open: Option<Standing>, suspends: Standing) -> Standing {
    open.map_or(suspends, |o| o.max(suspends))
}

/// Checks that a suspension held by `held` may end. `owner_answers`: the owner is an active person, or a team with an
/// active member.
///
/// # Errors
/// [`ResumeRefused`], for an admin too when nobody answers for the agent.
pub fn may_resume(
    held: Standing,
    asks: Standing,
    owner_answers: bool,
) -> Result<(), ResumeRefused> {
    if asks < held {
        return Err(ResumeRefused::ByAdmin);
    }
    if !owner_answers {
        return Err(ResumeRefused::NoOwner);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_owner_cannot_undo_an_admins_suspension() {
        use Standing::{OrgAdmin, Owner};
        assert_eq!(
            may_resume(OrgAdmin, Owner, true),
            Err(ResumeRefused::ByAdmin)
        );
        assert_eq!(may_resume(OrgAdmin, OrgAdmin, true), Ok(()));
        assert_eq!(may_resume(Owner, Owner, true), Ok(()));
        assert_eq!(may_resume(Owner, OrgAdmin, true), Ok(()));
    }

    #[test]
    fn the_admins_suspension_holds_in_either_order() {
        use Standing::{OrgAdmin, Owner};
        assert_eq!(held_by(None, Owner), Owner);
        assert_eq!(held_by(Some(Owner), OrgAdmin), OrgAdmin);
        assert_eq!(held_by(Some(OrgAdmin), Owner), OrgAdmin);
    }

    #[test]
    fn nobody_resumes_an_agent_without_an_owner() {
        for asks in [Standing::Owner, Standing::OrgAdmin] {
            assert_eq!(
                may_resume(Standing::Owner, asks, false),
                Err(ResumeRefused::NoOwner)
            );
        }
    }
}
