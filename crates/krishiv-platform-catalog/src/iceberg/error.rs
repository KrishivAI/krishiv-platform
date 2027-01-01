// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST surface's refusals: each knows its status, the exception name clients map (`error.type`)
//! and our error class. A name the caller cannot see is the same refusal as a name that does not exist, so no
//! variant says which.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_types::log::Cause;

use crate::branches::view::BranchCommitError;
use crate::iceberg::commit::admission::AdmissionRefusal;
use crate::iceberg::commit::check::{CheckError, ReadError};
use crate::iceberg::commit::hooks::HookRefusal;
use crate::iceberg::commit::location::PathOutsideTable;
use crate::iceberg::commit::requirements::CommitFailed;
use crate::iceberg::wire::{ErrorModel, ErrorResponse};
use crate::names::NameError;

/// The class of [`IcebergError::PrincipalRequired`].
pub const PRINCIPAL_REQUIRED: &str = "KRISHIV_CATALOG_PRINCIPAL_REQUIRED";

/// Why an Iceberg REST call was refused.
#[derive(Debug, thiserror::Error)]
pub enum IcebergError {
    /// The warehouse names no catalog the caller can see (a share warehouse too).
    #[error("the warehouse `{0}` does not exist")]
    NoSuchWarehouse(String),
    /// The warehouse's workspace was renamed within 90 days: the new warehouse is in the details.
    #[error("the workspace of the warehouse `{old}` was renamed; its warehouse is now `{new}`")]
    WarehouseRenamed {
        /// The warehouse asked for.
        old: String,
        /// The warehouse now.
        new: String,
    },
    /// The namespace does not exist or the caller cannot see it.
    #[error("the namespace `{0}` does not exist")]
    NoSuchNamespace(String),
    /// The table does not exist or the caller cannot see it.
    #[error("the table `{0}` does not exist")]
    NoSuchTable(String),
    /// The view does not exist or the caller cannot see it.
    #[error("the view `{0}` does not exist")]
    NoSuchView(String),
    /// A live table or view of the target schema already has the name asked for a view.
    #[error("a table or view `{0}` already exists")]
    ViewExists(String),
    /// Another replace of the view came first, or it is not the view the client read.
    #[error("the view changed since it was read: {0}")]
    ViewChanged(String),
    /// A change of what a view's text does, or of whose rights it runs with, by someone who does not own it.
    #[error("only the owner of a view may change {0}")]
    ViewOwnerOnly(&'static str),
    /// A live namespace already has the name.
    #[error("the namespace `{0}` already exists")]
    NamespaceExists(String),
    /// A live catalog of the workspace already has the name.
    #[error("the catalog `{0}` already exists")]
    CatalogExists(String),
    /// A live table or view of the target schema already has the name.
    #[error("the table `{0}` already exists")]
    TableExists(String),
    /// The namespace still holds objects.
    #[error("the namespace `{0}` is not empty")]
    NamespaceNotEmpty(String),
    /// A namespace of more than one level.
    #[error("namespaces have one level here; `{0}` has more")]
    NestedNamespace(String),
    /// A name the create check refuses.
    #[error("{0}")]
    BadName(#[from] NameError),
    /// A malformed request.
    #[error("{0}")]
    BadRequest(String),
    /// The `if_version` of a replace is not the object's version any more.
    #[error("`{0}` changed since it was read")]
    VersionMoved(String),
    /// A metric view past a size limit.
    #[error("the metric view is past the limit on its {0}")]
    MetricViewTooLarge(&'static str),
    /// The name is held by an object of another kind, named only to a caller who sees it.
    #[error("`{name}` already exists")]
    NameTaken {
        /// The name, qualified.
        name: String,
        /// The holder's kind, when the caller can see it.
        existing_kind: Option<&'static str>,
    },
    /// A properties update that both sets and removes these keys.
    #[error("keys both updated and removed: {}", .0.join(", "))]
    UpdatedAndRemoved(Vec<String>),
    /// A write in the read-only `system` catalog.
    #[error("the catalog `system` is read-only")]
    ReadOnlyCatalog,
    /// The request carries no credential the platform accepts.
    #[error("the request is not signed in")]
    NotAuthorized,
    /// The caller sees the object but does not hold the verb the operation needs.
    #[error("{0}")]
    Forbidden(String),
    /// A compute-internal call names no principal the calling member runs a statement for (the principal
    /// owning an open statement on the token's member). The message says which part is missing, never whose
    /// statements exist.
    #[error("{0}")]
    PrincipalRequired(&'static str),
    /// A row filter or a column mask applies to the caller's read of this table, and an Iceberg client would get
    /// its files whole.
    #[error(
        "a row filter or a column mask applies to your reads of `{0}`, so its files are not handed out; read it through a compute"
    )]
    PolicyRequiresEngine(String),
    /// The admission gate refused the commit.
    #[error("{0}")]
    Admission(#[from] AdmissionRefusal),
    /// A commit's requirement does not hold against the stored metadata: the client retries.
    #[error("{0}")]
    CommitFailed(#[from] CommitFailed),
    /// A commit brought a path outside its table's location.
    #[error("{0}")]
    PathOutsideTable(#[from] PathOutsideTable),
    /// A request names a location other than the managed table's or view's folder.
    #[error("a managed table's or view's location is its folder `{0}`; the request named another")]
    ManagedLocation(String),
    /// A `registerTable` in a managed catalog.
    #[error("a managed catalog does not register tables: create the table and commit to it")]
    RegisterNotAllowed,
    /// An operation this catalog does not offer yet; the message names it.
    #[error("{0} is not offered yet")]
    NotOffered(&'static str),
    /// A veto hook refused the commit.
    #[error("{0}")]
    Hook(#[from] HookRefusal),
    /// A commit sets or removes a ref under the prefix the platform keeps for its branches.
    #[error(
        "the ref name `{0}` is kept for the platform's branches: use another name, or discard the branch"
    )]
    BranchRefReserved(String),
    /// A commit through a branch that the branch cannot take.
    #[error("{0}")]
    Branch(#[from] BranchCommitError),
    /// The commit did not finish within its deadline: it did not happen, and the client may retry.
    #[error("the commit did not finish in time; retry it")]
    CommitDeadline,
    /// The object store did not answer a commit's reads or its metadata write: the commit did not happen. A `409`, as an Iceberg
    /// client takes any `5xx` of a commit, `503` included, as an unknown commit state (1.10.0's
    /// `ErrorHandlers.CommitErrorHandler`). The cause goes to the log only.
    #[error("the table's storage did not answer; retry the commit")]
    ObjectStore(String),
    /// The object store or a rule refused a key for the table.
    #[error("the object store does not give a key for this table")]
    KeyRefused,
    /// The object store gives keys, and gave none now. The cause goes to the log only.
    #[error("the object store gives no keys now; try again")]
    KeysUnavailable(Cause),
    /// The principal or the install asked for too many keys.
    #[error("too many storage keys were asked for; try again later")]
    TooManyKeys {
        /// When to ask again.
        retry_after: Duration,
    },
    /// A refusal of a request that names several tables, with the one it is about, as the client or its full name
    /// has it. Everything but the message and the details is the refusal's own.
    #[error("the table `{table}`: {source}")]
    InTable {
        /// The table.
        table: String,
        /// Why; never an `InTable` itself ([`IcebergError::in_table`]).
        source: Box<IcebergError>,
    },
    /// The store failed.
    #[error("the catalog's store failed")]
    Store(#[from] sqlx::Error),
    /// The store's transaction could not be opened or committed.
    #[error("the catalog's store failed")]
    Transaction(#[from] krishiv_platform_store::StoreError),
}

impl From<CheckError> for IcebergError {
    fn from(e: CheckError) -> Self {
        match e {
            CheckError::Outside(e) => Self::PathOutsideTable(e),
            CheckError::Read {
                source: ReadError::Store(message),
                ..
            } => Self::ObjectStore(message),
            CheckError::Stopped(_) => Self::Store(sqlx::Error::WorkerCrashed),
            e => Self::BadRequest(e.to_string()),
        }
    }
}

impl IcebergError {
    /// The refusal with the table it is about, for a request that names several. A failure of the catalog's store is
    /// about no table, and a refusal that names its table already keeps it.
    #[must_use]
    pub fn in_table(self, table: &str) -> Self {
        match self {
            Self::Store(_) | Self::Transaction(_) | Self::InTable { .. } => self,
            source => Self::InTable {
                table: table.to_owned(),
                source: Box::new(source),
            },
        }
    }

    /// The refusal without the table [`IcebergError::in_table`] put to it.
    #[must_use]
    pub fn root(&self) -> &Self {
        match self {
            Self::InTable { source, .. } => source.root(),
            _ => self,
        }
    }

    /// Whether a commit was refused because the table had changed since its writer read it. An object store that did not
    /// answer is none, though a client is told to try again in the same way.
    #[must_use]
    pub fn is_conflict(&self) -> bool {
        matches!(
            self.root(),
            Self::CommitFailed(_)
                | Self::ViewChanged(_)
                | Self::Branch(BranchCommitError::Stale { .. })
        )
    }

    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> u16 {
        match self {
            Self::InTable { source, .. } => source.status(),
            Self::NoSuchWarehouse(_)
            | Self::WarehouseRenamed { .. }
            | Self::NoSuchNamespace(_)
            | Self::NoSuchTable(_)
            | Self::NoSuchView(_) => 404,
            Self::NamespaceExists(_)
            | Self::CatalogExists(_)
            | Self::TableExists(_)
            | Self::ViewExists(_)
            | Self::ViewChanged(_)
            | Self::NamespaceNotEmpty(_)
            | Self::CommitFailed(_)
            | Self::CommitDeadline
            | Self::ObjectStore(_)
            | Self::NameTaken { .. } => 409,
            Self::VersionMoved(_) => 412,
            Self::NestedNamespace(_)
            | Self::BadName(_)
            | Self::BadRequest(_)
            | Self::PathOutsideTable(_)
            | Self::ManagedLocation(_)
            | Self::BranchRefReserved(_)
            | Self::RegisterNotAllowed
            | Self::MetricViewTooLarge(_) => 400,
            Self::UpdatedAndRemoved(_) => 422,
            Self::Branch(BranchCommitError::Stale { .. }) => 409,
            Self::Branch(_) => 400,
            Self::NotOffered(_) => 501,
            Self::NotAuthorized => 401,
            Self::ReadOnlyCatalog
            | Self::Forbidden(_)
            | Self::ViewOwnerOnly(_)
            | Self::PrincipalRequired(_)
            | Self::PolicyRequiresEngine(_)
            | Self::KeyRefused => 403,
            Self::TooManyKeys { .. } => 429,
            Self::KeysUnavailable(_) => 503,
            Self::Admission(e) => e.status(),
            Self::Hook(e) => e.status(),
            Self::Store(_) | Self::Transaction(_) => 500,
        }
    }

    /// The exception name of the specification's error body (`error.type`).
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InTable { source, .. } => source.kind(),
            Self::NoSuchWarehouse(_) | Self::WarehouseRenamed { .. } => "NoSuchWarehouseException",
            Self::Admission(e) => e.kind(),
            Self::NoSuchNamespace(_) => "NoSuchNamespaceException",
            Self::NoSuchTable(_) => "NoSuchTableException",
            Self::NoSuchView(_) => "NoSuchViewException",
            Self::NamespaceExists(_)
            | Self::CatalogExists(_)
            | Self::TableExists(_)
            | Self::ViewExists(_)
            | Self::NameTaken { .. } => "AlreadyExistsException",
            Self::NamespaceNotEmpty(_) => "NamespaceNotEmptyException",
            Self::CommitFailed(_)
            | Self::ViewChanged(_)
            | Self::VersionMoved(_)
            | Self::CommitDeadline
            | Self::ObjectStore(_) => "CommitFailedException",
            Self::NestedNamespace(_)
            | Self::BadName(_)
            | Self::BadRequest(_)
            | Self::PathOutsideTable(_)
            | Self::ManagedLocation(_)
            | Self::RegisterNotAllowed
            | Self::MetricViewTooLarge(_)
            | Self::BranchRefReserved(_)
            | Self::Hook(
                HookRefusal::SnapshotPinnedByBranch { .. }
                | HookRefusal::BranchBaseNotRead { .. }
                | HookRefusal::SnapshotPinnedByStream { .. }
                | HookRefusal::SnapshotPinnedByView { .. },
            ) => "BadRequestException",
            Self::Branch(BranchCommitError::Stale { .. }) => "CommitFailedException",
            Self::Branch(_) => "BadRequestException",
            Self::NotOffered(_) => "UnsupportedOperationException",
            Self::UpdatedAndRemoved(_) => "UnprocessableEntityException",
            Self::NotAuthorized => "NotAuthorizedException",
            Self::ReadOnlyCatalog
            | Self::Forbidden(_)
            | Self::PrincipalRequired(_)
            | Self::PolicyRequiresEngine(_)
            | Self::KeyRefused
            | Self::ViewOwnerOnly(_)
            | Self::Hook(_) => "ForbiddenException",
            Self::TooManyKeys { .. } => "TooManyRequestsException",
            Self::KeysUnavailable(_) => "ServiceUnavailableException",
            Self::Store(_) | Self::Transaction(_) => "ServiceFailureException",
        }
    }

    /// Our error class, when the refusal has one.
    #[must_use]
    pub fn error_class(&self) -> Option<&'static str> {
        match self {
            Self::InTable { source, .. } => source.error_class(),
            Self::WarehouseRenamed { .. } => Some("KRISHIV_WAREHOUSE_RENAMED"),
            Self::PathOutsideTable(_) => Some("KRISHIV_COMMIT_PATH_OUTSIDE_TABLE"),
            Self::ManagedLocation(_) => Some("KRISHIV_MANAGED_LOCATION_NOT_ALLOWED"),
            Self::RegisterNotAllowed => Some("KRISHIV_REGISTER_NOT_ALLOWED"),
            Self::BadName(e) => e.error_class(),
            Self::Admission(e) => Some(e.error_class()),
            Self::Hook(e) => Some(e.error_class()),
            Self::BranchRefReserved(_) => Some("KRISHIV_BRANCH_REF_RESERVED"),
            Self::Branch(
                BranchCommitError::TableChange(_) | BranchCommitError::ForeignStatistics { .. },
            ) => Some("KRISHIV_BRANCH_TABLE_CHANGE"),
            Self::Branch(BranchCommitError::OtherRef(_) | BranchCommitError::MainRef(_)) => {
                Some("KRISHIV_BRANCH_OTHER_REF")
            }
            Self::CommitDeadline => Some("KRISHIV_COMMIT_DEADLINE"),
            Self::PrincipalRequired(_) => Some(PRINCIPAL_REQUIRED),
            Self::PolicyRequiresEngine(_) => Some("KRISHIV_POLICY_REQUIRES_ENGINE"),
            Self::KeyRefused => Some("KRISHIV_STORAGE_KEY_REFUSED"),
            Self::MetricViewTooLarge(_) => Some("KRISHIV_METRIC_VIEW_TOO_LARGE"),
            Self::KeysUnavailable(_) => Some("KRISHIV_STORAGE_KEYS_UNAVAILABLE"),
            _ => None,
        }
    }

    /// When the client may ask again, for the `Retry-After` header.
    #[must_use]
    pub fn retry_after(&self) -> Option<Duration> {
        match self.root() {
            Self::TooManyKeys { retry_after } => Some(*retry_after),
            _ => None,
        }
    }

    /// The details of the body: the new warehouse of a renamed one.
    #[must_use]
    pub fn details(&self) -> BTreeMap<String, String> {
        match self {
            Self::InTable { table, source } => {
                let mut details = source.details();
                details.insert("table".to_owned(), table.clone());
                details
            }
            Self::WarehouseRenamed { new, .. } => {
                BTreeMap::from([("warehouse".to_owned(), new.clone())])
            }
            Self::PathOutsideTable(e) => BTreeMap::from([("path".to_owned(), e.path.clone())]),
            Self::MetricViewTooLarge(limit) => {
                BTreeMap::from([("limit".to_owned(), (*limit).to_owned())])
            }
            Self::NameTaken {
                existing_kind: Some(kind),
                ..
            } => BTreeMap::from([("existing_kind".to_owned(), (*kind).to_owned())]),
            Self::Hook(HookRefusal::QuotaExceeded {
                scope,
                limit,
                room,
                adding,
            }) => BTreeMap::from([
                ("quota".to_owned(), (*scope).to_owned()),
                ("limit".to_owned(), limit.to_string()),
                ("room".to_owned(), room.to_string()),
                ("adding".to_owned(), adding.to_string()),
            ]),
            Self::Admission(AdmissionRefusal::WorkspaceFrozen(reason)) => {
                BTreeMap::from([("reason".to_owned(), reason.as_str().to_owned())])
            }
            Self::Hook(HookRefusal::ExpiryBelowFloor { snapshot_id, .. }) => {
                BTreeMap::from([("snapshot_id".to_owned(), snapshot_id.to_string())])
            }
            Self::Hook(HookRefusal::SnapshotPinnedByBranch {
                snapshot_id,
                branch,
            }) => BTreeMap::from([
                ("snapshot_id".to_owned(), snapshot_id.to_string()),
                ("branch".to_owned(), branch.clone()),
            ]),
            Self::Hook(HookRefusal::BranchBaseNotRead { branch }) => {
                BTreeMap::from([("branch".to_owned(), branch.clone())])
            }
            Self::Hook(HookRefusal::SnapshotPinnedByStream {
                snapshot_id,
                stream,
            }) => BTreeMap::from([
                ("snapshot_id".to_owned(), snapshot_id.to_string()),
                ("stream".to_owned(), stream.clone()),
            ]),
            Self::Hook(HookRefusal::SnapshotPinnedByView { snapshot_id }) => {
                BTreeMap::from([("snapshot_id".to_owned(), snapshot_id.to_string())])
            }
            Self::BranchRefReserved(name) => BTreeMap::from([("ref".to_owned(), name.clone())]),
            _ => BTreeMap::new(),
        }
    }

    /// The error body, with the request's support id. A store failure's message says nothing of the store.
    #[must_use]
    pub fn body(&self, support_id: &str) -> ErrorResponse {
        ErrorResponse {
            error: ErrorModel {
                message: self.to_string(),
                kind: self.kind().to_owned(),
                code: self.status(),
                krishiv_error_class: self.error_class().map(str::to_owned),
                details: self.details(),
                support_id: support_id.to_owned(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_check_is_the_clients_and_a_failed_store_is_not() {
        let read = |source| CheckError::Read {
            path: "s3://b/t/l".into(),
            source,
        };
        let of = |e: CheckError| {
            let e = IcebergError::from(e);
            (e.status(), e.kind(), e.error_class())
        };
        let bad = (400, "BadRequestException", None);
        assert_eq!(of(read(ReadError::Missing)), bad);
        assert_eq!(of(read(ReadError::TooLarge)), bad);
        assert_eq!(of(CheckError::TooMuch { limit: 1 }), bad);
        assert_eq!(of(CheckError::Malformed("x".into())), bad);
        let path = "s3://o/x".into();
        assert_eq!(
            of(CheckError::Outside(PathOutsideTable { path })),
            (
                400,
                "BadRequestException",
                Some("KRISHIV_COMMIT_PATH_OUTSIDE_TABLE")
            )
        );
        let failed = IcebergError::from(read(ReadError::Store("http 10.0.0.1".into())));
        assert_eq!(failed.status(), 409);
        assert_eq!(failed.kind(), "CommitFailedException");
        assert!(!failed.to_string().contains("10.0.0.1"));
    }

    #[test]
    fn each_refusal_has_its_status_and_exception() {
        let cases = [
            (
                IcebergError::NoSuchNamespace("a".into()),
                404,
                "NoSuchNamespaceException",
            ),
            (
                IcebergError::NoSuchTable("a.b".into()),
                404,
                "NoSuchTableException",
            ),
            (
                IcebergError::NoSuchView("a.b".into()),
                404,
                "NoSuchViewException",
            ),
            (
                IcebergError::ViewExists("a.b".into()),
                409,
                "AlreadyExistsException",
            ),
            (
                IcebergError::ViewChanged("a.b".into()),
                409,
                "CommitFailedException",
            ),
            (
                IcebergError::ViewOwnerOnly("changing its text"),
                403,
                "ForbiddenException",
            ),
            (
                IcebergError::NamespaceExists("a".into()),
                409,
                "AlreadyExistsException",
            ),
            (
                IcebergError::CatalogExists("samples".into()),
                409,
                "AlreadyExistsException",
            ),
            (
                IcebergError::TableExists("a.b".into()),
                409,
                "AlreadyExistsException",
            ),
            (
                IcebergError::NamespaceNotEmpty("a".into()),
                409,
                "NamespaceNotEmptyException",
            ),
            (
                IcebergError::NestedNamespace("a.b".into()),
                400,
                "BadRequestException",
            ),
            (
                IcebergError::CommitFailed(CommitFailed("x".into())),
                409,
                "CommitFailedException",
            ),
            (
                IcebergError::UpdatedAndRemoved(vec!["b".into()]),
                422,
                "UnprocessableEntityException",
            ),
            (
                IcebergError::PathOutsideTable(PathOutsideTable {
                    path: "s3://x/y".into(),
                }),
                400,
                "BadRequestException",
            ),
            (IcebergError::ReadOnlyCatalog, 403, "ForbiddenException"),
            (IcebergError::KeyRefused, 403, "ForbiddenException"),
            (
                IcebergError::KeysUnavailable(Cause::new("x")),
                503,
                "ServiceUnavailableException",
            ),
            (
                IcebergError::TooManyKeys {
                    retry_after: std::time::Duration::from_secs(1),
                },
                429,
                "TooManyRequestsException",
            ),
            (IcebergError::RegisterNotAllowed, 400, "BadRequestException"),
            (
                IcebergError::NotOffered("x"),
                501,
                "UnsupportedOperationException",
            ),
            (
                BranchCommitError::TableChange("add-schema").into(),
                400,
                "BadRequestException",
            ),
            (
                BranchCommitError::Stale {
                    expected: None,
                    found: Some(1),
                }
                .into(),
                409,
                "CommitFailedException",
            ),
            (IcebergError::NotAuthorized, 401, "NotAuthorizedException"),
            (
                IcebergError::Forbidden("no".into()),
                403,
                "ForbiddenException",
            ),
            (
                IcebergError::PolicyRequiresEngine("s.t".into()),
                403,
                "ForbiddenException",
            ),
        ];
        for (error, status, kind) in cases {
            assert_eq!((error.status(), error.kind()), (status, kind), "{error}");
        }
    }

    #[test]
    fn a_renamed_warehouse_names_the_new_one_in_its_details() {
        let error = IcebergError::WarehouseRenamed {
            old: "old/acme".into(),
            new: "new/acme".into(),
        };
        let body = error.body("s1");
        assert_eq!(body.error.code, 404);
        assert_eq!(
            body.error.krishiv_error_class.as_deref(),
            Some("KRISHIV_WAREHOUSE_RENAMED")
        );
        assert_eq!(
            body.error.details.get("warehouse").map(String::as_str),
            Some("new/acme")
        );
        assert_eq!(body.error.support_id, "s1");
    }

    #[test]
    fn a_reserved_name_carries_its_class() {
        let error = IcebergError::BadName(NameError::Reserved { name: "__x".into() });
        assert_eq!(error.status(), 400);
        assert_eq!(error.error_class(), Some("KRISHIV_NAME_RESERVED"));
        let error = IcebergError::BadName(NameError::Empty);
        assert_eq!(error.error_class(), None);
    }

    #[test]
    fn a_store_failure_says_nothing_of_the_store() {
        let error = IcebergError::Store(sqlx::Error::Protocol("password=hunter2".into()));
        let body = error.body("s");
        assert_eq!(body.error.code, 500);
        assert!(!body.error.message.contains("hunter2"));
    }

    #[test]
    fn a_hook_refusal_is_forbidden_with_its_class_and_facts() {
        let error = IcebergError::from(HookRefusal::QuotaExceeded {
            scope: "schema",
            limit: 100,
            room: 4,
            adding: 9,
        });
        let body = error.body("s");
        assert_eq!(body.error.code, 403);
        assert_eq!(body.error.kind, "ForbiddenException");
        assert_eq!(
            body.error.krishiv_error_class.as_deref(),
            Some("quota_exceeded")
        );
        assert_eq!(
            body.error.details.get("quota").map(String::as_str),
            Some("schema")
        );
        assert_eq!(
            body.error.details.get("room").map(String::as_str),
            Some("4")
        );
        let error = IcebergError::from(HookRefusal::ExpiryBelowFloor {
            snapshot_id: 5,
            period_ms: 1,
        });
        assert_eq!(
            error.details().get("snapshot_id").map(String::as_str),
            Some("5")
        );
        let error = IcebergError::from(HookRefusal::SyncTargetOwned);
        assert_eq!(error.error_class(), Some("KRISHIV_SYNC_TARGET_OWNED"));
        assert!(error.details().is_empty());
    }

    #[test]
    fn only_a_changed_table_or_view_is_a_conflict() {
        let stale = BranchCommitError::Stale {
            expected: Some(1),
            found: Some(2),
        };
        for e in [
            IcebergError::CommitFailed(CommitFailed("x".into())),
            IcebergError::Branch(stale),
            IcebergError::ViewChanged("x".into()),
        ] {
            assert!(e.is_conflict(), "{e:?}");
        }
        // Each asks the client to try again as a conflict does, but no other commit came first.
        for e in [
            IcebergError::ObjectStore("read: no route".into()),
            IcebergError::CommitDeadline,
            IcebergError::from(AdmissionRefusal::TableReconciling),
        ] {
            assert_eq!(e.status(), 409, "{e:?}");
            assert!(!e.is_conflict(), "{e:?}");
        }
    }

    #[test]
    fn a_refusal_of_one_table_of_several_keeps_its_answer_and_names_the_table() {
        let plain = || IcebergError::CommitFailed(CommitFailed("x".into()));
        let named = plain().in_table("Acme.n.u");
        assert_eq!(
            (named.status(), named.kind(), named.error_class()),
            (plain().status(), plain().kind(), plain().error_class())
        );
        assert!(named.is_conflict());
        assert_eq!(
            named.details().get("table").map(String::as_str),
            Some("Acme.n.u")
        );
        // The first name stays.
        assert_eq!(
            named
                .in_table("Acme.n.t")
                .details()
                .get("table")
                .map(String::as_str),
            Some("Acme.n.u")
        );
    }

    #[test]
    fn an_admission_refusal_keeps_its_status_class_and_reason() {
        use crate::iceberg::commit::admission::FreezeReason;
        let body =
            IcebergError::from(AdmissionRefusal::WorkspaceFrozen(FreezeReason::Unpaid)).body("s");
        assert_eq!(body.error.code, 403);
        assert_eq!(body.error.kind, "ForbiddenException");
        assert_eq!(
            body.error.krishiv_error_class.as_deref(),
            Some("KRISHIV_WORKSPACE_FROZEN")
        );
        assert_eq!(
            body.error.details.get("reason").map(String::as_str),
            Some("unpaid")
        );
        let error = IcebergError::from(AdmissionRefusal::TableReconciling);
        assert_eq!(
            (error.status(), error.kind()),
            (409, "CommitFailedException")
        );
        assert!(error.details().is_empty());
    }
}
