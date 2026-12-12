// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Step 2 of the commit path, the admission gate (T4): a commit is refused when the caller's token is revoked,
//! the caller is suspended, the workspace is frozen (offboarding, an unpaid account in the cloud, MS6), the table
//! is in a frozen personal schema, or the table is `reconciling` after a restore of the catalog. The caller (part
//! 2's route) reads the flags; step 7 checks the same flags again inside its transaction. Nothing here reads the
//! store.

/// Why a workspace is frozen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FreezeReason {
    /// The organization is being offboarded.
    Offboarding,
    /// The cloud account is unpaid (MS6).
    Unpaid,
}

impl FreezeReason {
    /// The reason's name in the refusal's details.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Offboarding => "offboarding",
            Self::Unpaid => "unpaid",
        }
    }
}

/// The flags step 2 checks, read by the caller before the commit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdmissionFlags {
    /// The caller's token is revoked.
    pub token_revoked: bool,
    /// The caller (a person, service principal or agent) is suspended.
    pub caller_suspended: bool,
    /// The workspace is frozen, and why.
    pub workspace_frozen: Option<FreezeReason>,
    /// The table is in a frozen personal schema.
    pub schema_frozen: bool,
    /// The table is `reconciling` after a restore of the catalog.
    pub table_reconciling: bool,
}

/// An admission refusal. The checks run in the order of the variants, so a revoked token is reported before
/// anything about the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionRefusal {
    /// The caller's token is revoked.
    #[error("the token is revoked")]
    TokenRevoked,
    /// The caller is suspended.
    #[error("the caller is suspended")]
    CallerSuspended,
    /// The workspace is frozen.
    #[error("the workspace is frozen ({})", .0.as_str())]
    WorkspaceFrozen(FreezeReason),
    /// The table is in a frozen personal schema.
    #[error("the table is in a frozen personal schema")]
    SchemaFrozen,
    /// The table is reconciling after a restore of the catalog; the client retries.
    #[error("the table is being reconciled after a restore; retry later")]
    TableReconciling,
}

impl AdmissionRefusal {
    /// The HTTP status: a revoked token is not signed in (401), a reconciling table is a conflict the client
    /// retries (409, Iceberg's `CommitFailedException`), the rest are forbidden (403).
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::TokenRevoked => 401,
            Self::TableReconciling => 409,
            Self::CallerSuspended | Self::WorkspaceFrozen(_) | Self::SchemaFrozen => 403,
        }
    }

    /// The exception name of the specification's error body.
    #[must_use]
    pub fn kind(self) -> &'static str {
        match self {
            Self::TokenRevoked => "NotAuthorizedException",
            Self::TableReconciling => "CommitFailedException",
            Self::CallerSuspended | Self::WorkspaceFrozen(_) | Self::SchemaFrozen => {
                "ForbiddenException"
            }
        }
    }

    /// The error class.
    #[must_use]
    pub fn error_class(self) -> &'static str {
        match self {
            Self::TokenRevoked => "KRISHIV_TOKEN_REVOKED",
            Self::CallerSuspended => "KRISHIV_PRINCIPAL_SUSPENDED",
            Self::WorkspaceFrozen(_) => "KRISHIV_WORKSPACE_FROZEN",
            Self::SchemaFrozen => "KRISHIV_SCHEMA_FROZEN",
            Self::TableReconciling => "KRISHIV_TABLE_RECONCILING",
        }
    }

    /// Whether the client may retry the same commit later.
    #[must_use]
    pub fn retryable(self) -> bool {
        matches!(self, Self::TableReconciling)
    }
}

/// Step 2: admit the commit or name the first flag that refuses it.
///
/// # Errors
/// The first [`AdmissionRefusal`] in the order of its variants.
pub fn admit(flags: &AdmissionFlags) -> Result<(), AdmissionRefusal> {
    if flags.token_revoked {
        return Err(AdmissionRefusal::TokenRevoked);
    }
    if flags.caller_suspended {
        return Err(AdmissionRefusal::CallerSuspended);
    }
    if let Some(reason) = flags.workspace_frozen {
        return Err(AdmissionRefusal::WorkspaceFrozen(reason));
    }
    if flags.schema_frozen {
        return Err(AdmissionRefusal::SchemaFrozen);
    }
    if flags.table_reconciling {
        return Err(AdmissionRefusal::TableReconciling);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_flag_admits() {
        assert_eq!(admit(&AdmissionFlags::default()), Ok(()));
    }

    #[test]
    fn each_flag_alone_refuses_with_its_class() {
        let cases = [
            (
                AdmissionFlags {
                    token_revoked: true,
                    ..AdmissionFlags::default()
                },
                AdmissionRefusal::TokenRevoked,
                401,
                "KRISHIV_TOKEN_REVOKED",
            ),
            (
                AdmissionFlags {
                    caller_suspended: true,
                    ..AdmissionFlags::default()
                },
                AdmissionRefusal::CallerSuspended,
                403,
                "KRISHIV_PRINCIPAL_SUSPENDED",
            ),
            (
                AdmissionFlags {
                    workspace_frozen: Some(FreezeReason::Unpaid),
                    ..AdmissionFlags::default()
                },
                AdmissionRefusal::WorkspaceFrozen(FreezeReason::Unpaid),
                403,
                "KRISHIV_WORKSPACE_FROZEN",
            ),
            (
                AdmissionFlags {
                    schema_frozen: true,
                    ..AdmissionFlags::default()
                },
                AdmissionRefusal::SchemaFrozen,
                403,
                "KRISHIV_SCHEMA_FROZEN",
            ),
            (
                AdmissionFlags {
                    table_reconciling: true,
                    ..AdmissionFlags::default()
                },
                AdmissionRefusal::TableReconciling,
                409,
                "KRISHIV_TABLE_RECONCILING",
            ),
        ];
        for (flags, refusal, status, class) in cases {
            assert_eq!(admit(&flags), Err(refusal));
            assert_eq!((refusal.status(), refusal.error_class()), (status, class));
        }
    }

    #[test]
    fn the_first_flag_in_order_wins() {
        let all = AdmissionFlags {
            token_revoked: true,
            caller_suspended: true,
            workspace_frozen: Some(FreezeReason::Offboarding),
            schema_frozen: true,
            table_reconciling: true,
        };
        assert_eq!(admit(&all), Err(AdmissionRefusal::TokenRevoked));
        let no_token = AdmissionFlags {
            token_revoked: false,
            ..all
        };
        assert_eq!(admit(&no_token), Err(AdmissionRefusal::CallerSuspended));
        let frozen = AdmissionFlags {
            caller_suspended: false,
            ..no_token
        };
        assert_eq!(
            admit(&frozen),
            Err(AdmissionRefusal::WorkspaceFrozen(FreezeReason::Offboarding))
        );
        let schema = AdmissionFlags {
            workspace_frozen: None,
            ..frozen
        };
        assert_eq!(admit(&schema), Err(AdmissionRefusal::SchemaFrozen));
    }

    #[test]
    fn only_reconciling_is_retryable_and_kinds_follow_status() {
        assert!(AdmissionRefusal::TableReconciling.retryable());
        assert!(!AdmissionRefusal::SchemaFrozen.retryable());
        assert_eq!(
            AdmissionRefusal::TokenRevoked.kind(),
            "NotAuthorizedException"
        );
        assert_eq!(
            AdmissionRefusal::TableReconciling.kind(),
            "CommitFailedException"
        );
        assert_eq!(
            AdmissionRefusal::WorkspaceFrozen(FreezeReason::Offboarding).kind(),
            "ForbiddenException"
        );
        assert_eq!(
            AdmissionRefusal::WorkspaceFrozen(FreezeReason::Offboarding).to_string(),
            "the workspace is frozen (offboarding)"
        );
    }
}
