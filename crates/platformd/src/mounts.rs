// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The modules `serve` mounts beside tenancy (core gap W2): the Iceberg REST catalog and the temporary
//! statement routes (HQ1-1), each over a fail-closed stand-in until its real side exists.
//!
//! **Fail closed, three ways.** The statement routes are `Credential::Needs` entries of the public table, so identity's
//! authenticator and the router's access check (`serve`'s `RoleCheck`, `USE` on the workspace) answer them first; their
//! own decision is `RUN` on the compute ([`DecisionStatements`], ID1-6's decision); and their engine is `serve`'s
//! [`ProgramEngine`](crate::program_engine::ProgramEngine) (HQ1-2b): `platformd`'s program certificate presented to
//! each member (CS13), never plain gRPC, and no call to a member before the certificate exists. The Iceberg routes are
//! not entries of the table (their root is the protocol's) and answer the specification's error body, so they are the
//! frame's protocol root (`ApiRouter::protocol`): inside the frame's support id, deadline, body limit and
//! authentication layer, their own answers keep their body, an error the frame makes for them (the deadline, an
//! unrouted path) is written in the specification's body (`frame_error`), and the root takes a bearer credential only
//! (the frame drops a cookie). Their gate is [`GrantGate`], over the caller's grants (J6-E3): a caller sees and may
//! what `decide` gives it, and a caller who does not see the workspace gets an absent warehouse. Their commits
//! (`updateTable`, `createTable`) run over the managed storage ([`crate::managed`]) when `KRISHIV_STORAGE_ROOT` is set,
//! else over [`NoCommits`]: refused before any read or write.
//!
//! `serve`'s authenticator wraps the Iceberg router too: it is inside the frame.
//!
//! **The commit deadline.** The root's deadline (`krishiv_platform_catalog::iceberg::routes::DEADLINE`) is the
//! sum of the commit's own limits: a change to them keeps it above, or a commit answers `503`, state unknown, where
//! it has a definite answer. The deadline runs from the request's arrival, so before `write_and_swap` is spawned
//! the commit refuses with the definite `CommitDeadline` `409` when less than `COMMIT_WITHIN` and a margin is left
//! of it; a state built with longer `CommitLimits` than the constants gets a root deadline computed from those limits.
//!
//! The forwarded-address rule (`krishiv_platform_api::forwarded`) wraps the whole listener, the Iceberg root
//! included: with the rule on, a request refused by the rule (a TCP peer outside the proxy networks, or a short or
//! malformed forwarded header) is answered in the API's error envelope, not the Iceberg specification's body (a
//! proxy misconfiguration, not a protocol error).

use std::sync::Arc;

use axum::Router;
use axum::extract::FromRef;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_api::{Caller, store_error};
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::routes::{IcebergState, routes};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::samples::install::{BundleFile, CopyFuture, SampleData};
use krishiv_platform_computes::compute_api::ComputeApi;
use krishiv_platform_computes::statement_api::{StatementApi, StatementEngine};
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_records::queries::{ManagedComputes, ManagedFuture};
use krishiv_platform_sandboxes::sandbox_api::SandboxApi;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::flags::REGISTRY;
use uuid::Uuid;

use crate::flag_routes::Flags;
use crate::grant_gate::GrantGate;
use crate::lineage_export::routes::LineageExports;
use crate::statement_access::DecisionStatements;
use crate::webhook_routes::Webhooks;

/// What the public router's handlers share: the store (tenancy, operations), the statement routes' state, the
/// compute routes' (`computes_mount`) and the sandbox routes' (`sandboxes_mount`).
#[derive(Debug, Clone)]
pub struct PublicState {
    store: Store,
    statements: StatementApi,
    computes: ComputeApi,
    sandboxes: SandboxApi,
    auth: AuthApi,
    webhooks: Webhooks,
    lineage_exports: LineageExports,
    flags: Flags,
}

impl PublicState {
    /// Over `engine`, `serve`'s [`ProgramEngine`](crate::program_engine::ProgramEngine).
    pub(crate) fn new(
        store: Store,
        auth: AuthApi,
        computes: ComputeApi,
        sandboxes: SandboxApi,
        engine: Arc<dyn StatementEngine>,
        webhooks: Webhooks,
        lineage_exports: LineageExports,
    ) -> Self {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let mut statements = StatementApi::new(
            store.clone(),
            Arc::new(DecisionStatements::new(store.clone(), Arc::clone(&clock))),
            engine,
            clock,
        );
        // One set of bounds for every path into the queue of starts.
        statements.admission = computes.rules.admission;
        statements.metrics = Arc::clone(&computes.metrics);
        Self {
            flags: Flags::new(store.clone(), REGISTRY),
            store,
            statements,
            computes,
            sandboxes,
            auth,
            webhooks,
            lineage_exports,
        }
    }
}

impl PublicState {
    /// The statement routes' state, which also starts a dashboard's statements.
    pub(crate) fn statements(&self) -> StatementApi {
        self.statements.clone()
    }
}

impl FromRef<PublicState> for AuthApi {
    fn from_ref(state: &PublicState) -> Self {
        state.auth.clone()
    }
}

impl FromRef<PublicState> for Store {
    fn from_ref(state: &PublicState) -> Self {
        state.store.clone()
    }
}

impl FromRef<PublicState> for StatementApi {
    fn from_ref(state: &PublicState) -> Self {
        state.statements.clone()
    }
}

impl FromRef<PublicState> for Webhooks {
    fn from_ref(state: &PublicState) -> Self {
        state.webhooks.clone()
    }
}

impl FromRef<PublicState> for LineageExports {
    fn from_ref(state: &PublicState) -> Self {
        state.lineage_exports.clone()
    }
}

impl FromRef<PublicState> for Flags {
    fn from_ref(state: &PublicState) -> Self {
        state.flags.clone()
    }
}

impl FromRef<PublicState> for ComputeApi {
    fn from_ref(state: &PublicState) -> Self {
        state.computes.clone()
    }
}

impl FromRef<PublicState> for SandboxApi {
    fn from_ref(state: &PublicState) -> Self {
        state.sandboxes.clone()
    }
}

/// The Iceberg side the REST routes and the samples install share, over [`GrantGate`] and `commits`: the managed
/// folder's ([`crate::managed::ManagedCommits`]) when a storage root is configured, else [`NoCommits`].
pub(crate) fn iceberg_state(store: Store, commits: Arc<dyn Commits>) -> IcebergState {
    let gate = GrantGate::new(store.clone());
    IcebergState::new(store, Arc::new(gate), commits).with_trash(crate::trash::trash())
}

/// The Iceberg REST routes below their root (the frame nests them), over `state` ([`iceberg_state`]).
pub(crate) fn iceberg(state: IcebergState) -> Router {
    routes(state)
}

/// The sample bundle when `KRISHIV_SAMPLES_DIR` is unset: no files, so an install fails at its first table with
/// the install's own "no files" failure (the row `failed`, retried by the next click once a bundle is there).
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoBundle;

impl SampleData for NoBundle {
    fn files(&self, _: &str) -> Vec<BundleFile> {
        Vec::new()
    }

    fn copy<'a>(&'a self, table: &'a str, name: &'a str, _: &'a str) -> CopyFuture<'a> {
        Box::pin(async move {
            Err(format!(
                "this server has no sample bundle (`{table}/{name}`)"
            ))
        })
    }
}

/// The Iceberg commit path when no managed storage root is configured (`KRISHIV_STORAGE_ROOT` unset): every commit
/// refused before it reads or writes anything.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NoCommits;

const NO_COMMITS: &str = "this server has no managed storage root (KRISHIV_STORAGE_ROOT)";

impl Commits for NoCommits {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(NoCommits)
    }

    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async { Err(sqlx::Error::Protocol(NO_COMMITS.to_owned())) })
    }

    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(NoCommits)
    }

    /// No managed storage is configured: a root no store serves. A create (or the samples install, the second
    /// caller) never commits under it, since its admission recheck (`recheck(..).flags`) refuses first.
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        NO_MANAGED_ROOT.to_owned()
    }
}

const NO_MANAGED_ROOT: &str = "unwired://no-managed-storage/";

impl Recheck for NoCommits {
    fn flags<'a>(
        &'a self,
        _: &'a mut sqlx::PgConnection,
        _: &'a [Uuid],
    ) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async { Err(sqlx::Error::Protocol(NO_COMMITS.to_owned())) })
    }

    fn tracking_lease<'a>(&'a self, _: &'a mut sqlx::PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async { Ok(false) })
    }
}

impl Files for NoCommits {
    fn read<'a>(&'a self, _: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async { Err(ReadError::Store(NO_COMMITS.to_owned())) })
    }
}

impl TableFiles for NoCommits {
    fn put_new<'a>(&'a self, _: &'a str, _: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async { Err(WriteError::NotWritten(NO_COMMITS.to_owned())) })
    }
}

/// Which computes a caller manages, for the query history's visibility (`krishiv_platform_records::queries`,
/// J6-D): the minimal access rule's answer (`RoleCheck`, roles only), where a workspace's `admin` role holds
/// `MANAGE` on every compute of the workspace and no other caller holds it on any. So an admin sees every query of
/// the workspace, anyone else their own. Every compute row counts, a deleted one's too (its queries stay listed for
/// the admin). A purged compute row is gone, so its history rows (kept longer, by their retention class) are listed
/// for their owners only, no longer for the admin, until ID1-6's grants. Read from the store on each call; ID1-6's
/// grants replace it (a compute's `MANAGE` grant).
pub(crate) struct AdminManaged {
    check: RoleCheck,
    store: Store,
}

impl AdminManaged {
    pub(crate) fn new(store: Store) -> Self {
        Self {
            check: RoleCheck::new(store.clone()),
            store,
        }
    }
}

impl ManagedComputes for AdminManaged {
    fn managed<'a>(&'a self, caller: &'a Caller, workspace: Uuid) -> ManagedFuture<'a> {
        Box::pin(async move {
            if !self
                .check
                .workspace_admin(caller, workspace)
                .await
                .map_err(store_error)?
            {
                return Ok(Vec::new());
            }
            let mut tx = self
                .store
                .workspace(caller.org_id, workspace)
                .await
                .map_err(store_error)?;
            let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM computes ORDER BY id")
                .fetch_all(&mut *tx)
                .await
                .map_err(|e| store_error(StoreError::Database(e)))?;
            tx.rollback().await.map_err(store_error)?;
            Ok(ids.iter().map(Uuid::to_string).collect())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> TableRow {
        TableRow {
            id: Uuid::new_v4(),
            schema_id: Uuid::new_v4(),
            name: "t".to_owned(),
            name_key: "t".to_owned(),
            owner_id: Uuid::new_v4(),
            location: "s3://b/t".to_owned(),
            metadata_location: None,
            policy_version: 0,
            managed: true,
        }
    }

    #[tokio::test]
    async fn no_commits_reads_and_writes_nothing() {
        let caller = Caller {
            org_id: Uuid::new_v4(),
            principal_id: Uuid::new_v4(),
        };
        let _recheck = NoCommits.recheck(caller.org_id, &Committer::caller(&caller, None));
        let files = NoCommits.files(caller.org_id, &Committer::caller(&caller, None), &table());
        assert!(matches!(
            files.read("s3://b/t/metadata/v1.json", 1024).await,
            Err(ReadError::Store(_))
        ));
        assert!(matches!(
            files.put_new("s3://b/t/metadata/v2.json", Vec::new()).await,
            Err(WriteError::NotWritten(_))
        ));
    }

    #[tokio::test]
    async fn no_bundle_lists_nothing_and_copies_nothing() {
        assert!(NoBundle.files("nation").is_empty());
        let refused = NoBundle
            .copy("nation", "part-0.parquet", "file:///r/x")
            .await;
        assert!(
            matches!(&refused, Err(e) if e.contains("no sample bundle")),
            "{refused:?}"
        );
    }
}
