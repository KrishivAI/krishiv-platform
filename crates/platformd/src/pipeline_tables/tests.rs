// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`CatalogSources`] and [`CatalogTables`] against Postgres, with the rights of a test's choice and
//! the row filters and column masks of the database.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::sync::{Arc, Mutex};

use krishiv_platform_access::decision::{Kind as NodeKind, Node};
use krishiv_platform_access::policy::read::applied;
use krishiv_platform_api::Caller;
use krishiv_platform_catalog::iceberg::commit::admission::AdmissionFlags;
use krishiv_platform_catalog::iceberg::commit::check::{Files, ReadError, ReadFuture};
use krishiv_platform_catalog::iceberg::commit::hooks::{TableFacts, Writer};
use krishiv_platform_catalog::iceberg::commit::route::{
    CommitFacts, Commits, TableFiles, WriteError, WriteFuture,
};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::gate::{
    Gate, Kind, Object, PolicedFuture, Verb, View, ViewFuture,
};
use krishiv_platform_catalog::iceberg::routes::IcebergState;
use krishiv_platform_catalog::iceberg::store::{self, TableRow};
use krishiv_platform_pipelines::seams::{
    DatasetClass, DatasetColumn, DatasetKind, DryRun, Member, Source, Sources, Subject,
    TableRights, Tables,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::grant_gate::GrantGate;
use crate::pipeline_sources::CatalogSources;
use crate::pipeline_tables::CatalogTables;

type TestResult = Result<(), Box<dyn Error>>;

const FILTERED: &str = "KRISHIV_PIPELINE_SOURCE_FILTERED";
const UNSUPPORTED: &str = "KRISHIV_PIPELINE_SOURCE_UNSUPPORTED";

/// What one principal may do, on every object alike.
#[derive(Debug, Clone, Copy)]
struct Rights {
    sees: bool,
    read: bool,
    write: bool,
    create: bool,
    manage: bool,
}

const ALL: Rights = Rights {
    sees: true,
    read: true,
    write: true,
    create: true,
    manage: true,
};

impl View for Rights {
    fn sees(&self, object: Object<'_>) -> bool {
        self.sees || !matches!(object, Object::Table { .. })
    }
    fn may(&self, verb: Verb, _: Object<'_>) -> bool {
        match verb {
            Verb::Read => self.read,
            Verb::Write => self.write,
            Verb::Create(Kind::Table | Kind::Schema) => self.create,
            Verb::Manage => self.manage,
            _ => true,
        }
    }
    fn permission_version(&self) -> i64 {
        1
    }
}

/// The rights by principal, and the gate that reads the policies. A principal without an entry is no member.
#[derive(Debug, Clone)]
struct Rules {
    rights: Arc<Mutex<BTreeMap<Uuid, Rights>>>,
    grants: GrantGate,
}

impl Rules {
    fn set(&self, principal: Uuid, rights: Rights) -> TestResult {
        self.rights
            .lock()
            .map_err(|e| e.to_string())?
            .insert(principal, rights);
        Ok(())
    }
}

impl Gate for Rules {
    fn view<'a>(&'a self, caller: &'a Caller, _: Uuid) -> ViewFuture<'a> {
        let rights = self
            .rights
            .lock()
            .ok()
            .and_then(|all| all.get(&caller.principal_id).copied());
        Box::pin(async move { Ok(rights.map(|r| Box::new(r) as Box<dyn View>)) })
    }

    fn policed<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        caller: &'a Caller,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a> {
        self.grants.policed(tx, caller, workspace_id, object)
    }

    fn protected<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        workspace_id: Uuid,
        object: Object<'a>,
    ) -> PolicedFuture<'a> {
        self.grants.protected(tx, workspace_id, object)
    }
}

/// Files by address.
#[derive(Debug, Clone, Default)]
struct Memory(Arc<Mutex<BTreeMap<String, Vec<u8>>>>);

impl Recheck for Memory {
    fn flags<'a>(&'a self, _: &'a mut PgConnection, _: &'a [Uuid]) -> TxFuture<'a, AdmissionFlags> {
        Box::pin(async { Ok(AdmissionFlags::default()) })
    }
    fn tracking_lease<'a>(&'a self, _: &'a mut PgConnection, _: i64) -> TxFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }
}

impl Files for Memory {
    fn read<'a>(&'a self, path: &'a str, _: u64) -> ReadFuture<'a> {
        Box::pin(async move {
            let files = self.0.lock().map_err(|e| ReadError::Store(e.to_string()))?;
            files.get(path).cloned().ok_or(ReadError::Missing)
        })
    }
}

impl TableFiles for Memory {
    fn put_new<'a>(&'a self, path: &'a str, bytes: Vec<u8>) -> WriteFuture<'a> {
        Box::pin(async move {
            self.0
                .lock()
                .map_err(|e| WriteError::NotWritten(e.to_string()))?
                .insert(path.to_owned(), bytes);
            Ok(())
        })
    }
}

impl Commits for Memory {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        Arc::new(self.clone())
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async {
            Ok(CommitFacts {
                facts: TableFacts::default(),
                writer: Writer::Client,
            })
        })
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        Arc::new(self.clone())
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        "s3://root/".to_owned()
    }
}

/// A workspace with the schema `main.sales`, a pipeline of `subject.owner`, and `caller`, who asks.
struct World {
    db: TestDb,
    rules: Rules,
    sources: CatalogSources,
    tables: CatalogTables,
    subject: Subject,
    caller: Caller,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
        let (owner, caller) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
            .bind(ws.to_string())
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state) \
             VALUES ($1, $2, 'Acme', 'acme', $3, 'local', 'active')",
        )
        .bind(org)
        .bind(ws)
        .bind(ws.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let writer = store::Writer {
            org_id: org,
            workspace_id: ws,
            principal: owner,
        };
        let mut tx = db.store.workspace(org, ws).await?;
        let catalog = store::create_managed_catalog(&mut tx, writer, "main").await?;
        store::create_schema(&mut tx, writer, &catalog, "sales", BTreeMap::new()).await?;
        tx.commit().await?;

        let rules = Rules {
            rights: Arc::default(),
            grants: GrantGate::new(db.store.clone()),
        };
        rules.set(owner, ALL)?;
        rules.set(caller, ALL)?;
        let state = IcebergState::new(
            db.store.clone(),
            Arc::new(rules.clone()),
            Arc::new(Memory::default()),
        );
        Ok(Self {
            sources: CatalogSources::new(state.clone()),
            tables: CatalogTables::new(db.store.clone(), state),
            db,
            rules,
            subject: Subject {
                org_id: org,
                workspace_id: ws,
                pipeline_id: Uuid::new_v4(),
                name: "orders".to_owned(),
                storage: "s3://root/pipelines/orders".to_owned(),
                owner,
            },
            caller: Caller {
                org_id: org,
                principal_id: caller,
            },
        })
    }

    async fn tx(&self) -> Result<TenantTx, Box<dyn Error>> {
        let (org, ws) = (self.subject.org_id, self.subject.workspace_id);
        Ok(self.db.store.workspace(org, ws).await?)
    }

    /// A team of `members`, which are made as people.
    async fn team(&self, members: &[Uuid]) -> Result<Uuid, Box<dyn Error>> {
        let (org, team) = (self.subject.org_id, Uuid::new_v4());
        let mut tx = self.db.store.organization(org).await?;
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key) \
             VALUES ($1, $2, 'team', $2::text, $2::text)",
        )
        .bind(org)
        .bind(team)
        .execute(&mut *tx)
        .await?;
        for &member in members {
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                 VALUES ($1, $2, 'person', $2::text, $2::text, $2::text || '@example.com', \
                         $2::text || '@example.com')",
            )
            .bind(org)
            .bind(member)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
            )
            .bind(org)
            .bind(team)
            .bind(member)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(team)
    }

    /// A policy of `kind` on `table` through a tag on it, or on its `column` when that is not empty.
    async fn policy(&self, table: Uuid, kind: &str, column: &str, except: &[Uuid]) -> TestResult {
        let (org, ws) = (self.subject.org_id, self.subject.workspace_id);
        let tag = Uuid::new_v4();
        let mut tx = self.tx().await?;
        sqlx::query(
            "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
             VALUES ($1, $2, $3, 'pii', 'pii', $3, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(tag)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tag_policies (org_id, workspace_id, id, tag_id, kind, expression, except_team_ids, \
                                       created_by) \
             VALUES ($1, $2, $3, $3, $4, 'NULL', $5, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(tag)
        .bind(kind)
        .bind(except)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO tag_assignments (org_id, workspace_id, id, tag_id, object_type, object_id, column_name, \
                                          assigned_by) \
             VALUES ($1, $2, $3, $3, 'table', $4, $5, $3)",
        )
        .bind(org)
        .bind(ws)
        .bind(tag)
        .bind(table.to_string())
        .bind(column)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The policies that apply when `who` reads `table`.
    async fn applied(&self, who: Uuid, table: Uuid) -> Result<Vec<Uuid>, Box<dyn Error>> {
        let path = [Node {
            kind: NodeKind::Table,
            id: table.to_string(),
            owner: None,
        }];
        let mut tx = self.tx().await?;
        Ok(applied(&mut tx, self.subject.workspace_id, who, &path).await?)
    }

    /// A table of the pipeline's owner, made for the engine's pipeline `of`.
    async fn table(&self, name: &str, of: Uuid) -> Result<Uuid, Box<dyn Error>> {
        Ok(self
            .tables
            .make(&self.subject, of, &dataset(name, &[]))
            .await?)
    }

    async fn view(&self, name: &str) -> TestResult {
        let id = Uuid::new_v4();
        let mut tx = self.tx().await?;
        sqlx::query(
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             SELECT $1, $2, $3, id, 'view', 'relation', $4, $4, $5, $5 FROM schemas WHERE name = 'sales'",
        )
        .bind(self.subject.org_id)
        .bind(self.subject.workspace_id)
        .bind(id)
        .bind(name)
        .bind(self.subject.owner)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO views (org_id, workspace_id, object_id, dialects, created_by) \
             VALUES ($1, $2, $3, '{\"spark\": \"SELECT 1\"}', $4)",
        )
        .bind(self.subject.org_id)
        .bind(self.subject.workspace_id)
        .bind(id)
        .bind(self.subject.owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Puts the table in the trash.
    async fn drop_table(&self, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        let done = sqlx::query(
            "UPDATE objects SET deleted_at = now(), deleted_by = $2, purge_after = now() + interval '1 day' \
             WHERE id = $1",
        )
        .bind(id)
        .bind(self.subject.owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(done.rows_affected(), 1);
        Ok(())
    }

    async fn resolve(&self, members: Vec<Member>) -> Result<Vec<Source>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let found = self
            .sources
            .resolve(&mut tx, &self.caller, &self.subject, &run(members))
            .await?;
        Ok(found)
    }

    /// The refusal of one dataset `main.sales.out` that reads `read`.
    async fn refused(&self, read: &str) -> Result<ApiError, Box<dyn Error>> {
        self.refused_run(vec![dataset("main.sales.out", &[read])])
            .await
    }

    async fn refused_run(&self, members: Vec<Member>) -> Result<ApiError, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        let run = run(members);
        let answer = self
            .sources
            .resolve(&mut tx, &self.caller, &self.subject, &run)
            .await;
        refusal_of(answer)
    }

    async fn hold(&self, sources: &[Source]) -> Result<Result<(), ApiError>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(self.sources.hold(&mut tx, &self.subject, sources).await)
    }

    async fn taken(
        &self,
        of: Option<Uuid>,
        names: &[&str],
    ) -> Result<Result<Vec<String>, ApiError>, Box<dyn Error>> {
        let names: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        let mut tx = self.tx().await?;
        Ok(self.tables.taken(&mut tx, &self.subject, of, &names).await)
    }

    async fn visible(
        &self,
        caller: &Caller,
        names: &[&str],
    ) -> Result<Vec<String>, Box<dyn Error>> {
        let names: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        let mut tx = self.tx().await?;
        let seen = self
            .tables
            .visible(&mut tx, caller, &self.subject, &names)
            .await?;
        Ok(seen)
    }
}

impl World {
    async fn rights(
        &self,
        caller: &Caller,
        name: &str,
    ) -> Result<Option<TableRights>, Box<dyn Error>> {
        let mut tx = self.tx().await?;
        Ok(self.tables.rights(&mut tx, caller, name).await?)
    }
}

fn dataset(name: &str, reads: &[&str]) -> Member {
    Member {
        name: name.to_owned(),
        kind: DatasetKind::MaterializedView,
        class: DatasetClass::Added,
        operators_match: true,
        reasons: Vec::new(),
        lints: Vec::new(),
        columns: vec![DatasetColumn {
            name: "id".to_owned(),
            data_type: json!("long"),
            doc: None,
        }],
        reads: reads.iter().map(|&r| r.to_owned()).collect(),
        user_code: false,
        check_actions: Vec::new(),
        auto_cdc: false,
        connections: Vec::new(),
        checks: Vec::new(),
    }
}

fn run(members: Vec<Member>) -> DryRun {
    DryRun {
        graph: "g".to_owned(),
        fingerprint: "f".to_owned(),
        compared_with: None,
        members,
    }
}

fn refusal_of<T>(answer: Result<T, ApiError>) -> Result<ApiError, Box<dyn Error>> {
    match answer {
        Ok(_) => Err("the call was not refused".into()),
        Err(error) => Ok(error),
    }
}

#[tokio::test]
async fn a_source_is_the_catalogs_table_and_the_pipelines_own_datasets_are_none() -> TestResult {
    let world = World::new().await?;
    let raw = world.table("main.sales.raw", Uuid::new_v4()).await?;
    let found = world
        .resolve(vec![
            dataset("main.sales.clean", &["main.sales.raw", "main.sales.raw"]),
            dataset("main.sales.totals", &["main.sales.clean", "clean"]),
        ])
        .await?;
    let [source] = found.as_slice() else {
        return Err(format!("one source, not {found:?}").into());
    };
    assert_eq!(source.dataset, "main.sales.clean");
    assert_eq!(source.name, "main.sales.raw");
    assert_eq!(source.table_id, Some(raw));
    assert_eq!(source.connection_id, None);
    let path = source.path.as_deref().unwrap_or_default();
    assert!(path.starts_with("s3://root/"), "{path}");
    Ok(())
}

#[tokio::test]
async fn a_read_of_a_removed_dataset_or_a_sink_is_checked_as_a_catalog_table() -> TestResult {
    let world = World::new().await?;
    let table_id = world.table("main.sales.old", Uuid::new_v4()).await?;
    let old = |kind, class| Member {
        kind,
        class,
        ..dataset("main.sales.old", &["main.sales.gone"])
    };
    let removed = old(DatasetKind::MaterializedView, DatasetClass::Removed);
    let sink = Member {
        reads: Vec::new(),
        ..old(DatasetKind::Sink, DatasetClass::Added)
    };
    let reader = dataset("main.sales.out", &["main.sales.old"]);
    for other in [removed.clone(), sink] {
        let sources = world.resolve(vec![other, reader.clone()]).await?;
        let ids: Vec<_> = sources.iter().map(|s| s.table_id).collect();
        assert_eq!(ids, [Some(table_id)]);
    }
    let me = world.caller.principal_id;
    world.rules.set(me, Rights { read: false, ..ALL })?;
    let error = world.refused_run(vec![removed, reader]).await?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    Ok(())
}

#[tokio::test]
async fn a_read_that_is_no_catalog_table_is_refused() -> TestResult {
    let world = World::new().await?;
    world.view("v").await?;
    for read in ["main.sales.v", "raw", "sales.raw"] {
        let error = world.refused(read).await?;
        assert_eq!(error.code(), ErrorCode::InvalidRequest, "{read}");
        assert_eq!(error.class(), Some(UNSUPPORTED), "{read}");
    }
    for read in ["main.sales.gone", "main.gone.raw", "gone.sales.raw"] {
        let error = world.refused(read).await?;
        assert_eq!(error.code(), ErrorCode::NotFound, "{read}");
    }
    let mut connected = dataset("main.sales.out", &[]);
    connected.connections = vec!["kafka".to_owned()];
    let error = world.refused_run(vec![connected]).await?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    assert_eq!(error.class(), Some(UNSUPPORTED));
    Ok(())
}

#[tokio::test]
async fn a_source_needs_the_callers_sight_and_right_to_read() -> TestResult {
    let world = World::new().await?;
    world.table("main.sales.raw", Uuid::new_v4()).await?;
    let me = world.caller.principal_id;

    world.rules.set(me, Rights { read: false, ..ALL })?;
    let error = world.refused("main.sales.raw").await?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);

    // An unseen table answers as one that is not there.
    world.rules.set(me, Rights { sees: false, ..ALL })?;
    let unseen = world.refused("main.sales.raw").await?;
    assert_eq!(unseen.code(), ErrorCode::NotFound);
    assert_eq!(unseen.message(), "`main.sales.raw` was not found.");
    Ok(())
}

#[tokio::test]
async fn a_caller_outside_the_workspace_resolves_nothing() -> TestResult {
    let world = World::new().await?;
    let stranger = Caller {
        org_id: world.subject.org_id,
        principal_id: Uuid::new_v4(),
    };
    let mut tx = world.tx().await?;
    let answer = world
        .sources
        .resolve(&mut tx, &stranger, &world.subject, &run(Vec::new()))
        .await;
    assert_eq!(refusal_of(answer)?.code(), ErrorCode::PermissionDenied);
    Ok(())
}

/// The policies: a row filter on the table, and a mask on its column.
const POLICIES: [(&str, &str); 2] = [("row_filter", ""), ("mask", "id")];

#[tokio::test]
async fn a_source_with_a_row_filter_or_a_column_mask_is_refused() -> TestResult {
    for (kind, column) in POLICIES {
        let world = World::new().await?;
        let raw = world.table("main.sales.raw", Uuid::new_v4()).await?;
        let held = world
            .resolve(vec![dataset("main.sales.out", &["main.sales.raw"])])
            .await?;
        world.policy(raw, kind, column, &[]).await?;
        let error = world.refused("main.sales.raw").await?;
        assert_eq!(error.code(), ErrorCode::PermissionDenied, "{kind}");
        assert_eq!(error.class(), Some(FILTERED), "{kind}");
        // A policy that came between the check and the deploy.
        assert_eq!(held.first().and_then(|s| s.table_id), Some(raw));
        let error = refusal_of(world.hold(&held).await?)?;
        assert_eq!(error.class(), Some(FILTERED), "{kind}");
    }
    Ok(())
}

/// The owner and the caller read the table as it is; the pipeline's copy would be open to others.
#[tokio::test]
async fn a_source_with_a_policy_is_refused_when_the_owner_and_the_caller_are_excepted() -> TestResult
{
    for (kind, column) in POLICIES {
        let world = World::new().await?;
        let raw = world.table("main.sales.raw", Uuid::new_v4()).await?;
        let members = || vec![dataset("main.sales.out", &["main.sales.raw"])];
        let held = world.resolve(members()).await?;
        let (owner, caller) = (world.subject.owner, world.caller.principal_id);
        let team = world.team(&[owner, caller]).await?;
        world.policy(raw, kind, column, &[team]).await?;
        for who in [owner, caller] {
            assert!(world.applied(who, raw).await?.is_empty(), "{kind}");
        }
        assert_eq!(world.applied(Uuid::new_v4(), raw).await?.len(), 1, "{kind}");

        let error = world.refused("main.sales.raw").await?;
        assert_eq!(error.class(), Some(FILTERED), "{kind}");
        let error = refusal_of(world.hold(&held).await?)?;
        assert_eq!(error.class(), Some(FILTERED), "{kind}");
        let mut tx = world.tx().await?;
        let answer = world
            .sources
            .resolve_for_run(&mut tx, &world.subject, &run(members()))
            .await;
        assert_eq!(refusal_of(answer)?.class(), Some(FILTERED), "{kind}");
    }
    Ok(())
}

#[tokio::test]
async fn a_dataset_needs_the_right_to_write_its_table_or_to_create_it() -> TestResult {
    let world = World::new().await?;
    world.table("main.sales.old", Uuid::new_v4()).await?;
    world.view("v").await?;
    let me = world.caller.principal_id;
    let old = || vec![dataset("main.sales.old", &[])];
    let new = || vec![dataset("main.sales.new", &[])];

    let no_write = Rights {
        write: false,
        ..ALL
    };
    world.rules.set(me, no_write)?;
    let error = world.refused_run(old()).await?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert!(world.resolve(new()).await?.is_empty());

    let no_create = Rights {
        create: false,
        ..ALL
    };
    world.rules.set(me, no_create)?;
    let error = world.refused_run(new()).await?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert!(world.resolve(old()).await?.is_empty());

    // A temporary view fills no table, and `Tables::taken` answers for a name that a view has.
    let mut temporary = dataset("scratch", &[]);
    temporary.kind = DatasetKind::TemporaryView;
    let members = vec![temporary, dataset("main.sales.v", &[])];
    assert!(world.resolve(members).await?.is_empty());

    let error = world
        .refused_run(vec![dataset("main.gone.out", &[])])
        .await?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    Ok(())
}

#[tokio::test]
async fn a_run_and_a_deploy_check_the_sources_with_the_owners_rights() -> TestResult {
    let world = World::new().await?;
    world.table("main.sales.raw", Uuid::new_v4()).await?;
    let members = || vec![dataset("main.sales.out", &["main.sales.raw"])];
    let sources = world.resolve(members()).await?;
    assert_eq!(sources.len(), 1);
    world.hold(&sources).await??;

    // The caller still may; the owner no longer.
    let owner = world.subject.owner;
    world.rules.set(owner, Rights { read: false, ..ALL })?;
    assert_eq!(world.resolve(members()).await?, sources);
    let error = refusal_of(world.hold(&sources).await?)?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    let mut tx = world.tx().await?;
    let answer = world
        .sources
        .resolve_for_run(&mut tx, &world.subject, &run(members()))
        .await;
    assert_eq!(refusal_of(answer)?.code(), ErrorCode::PermissionDenied);
    Ok(())
}

#[tokio::test]
async fn a_source_that_was_dropped_or_replaced_is_not_held() -> TestResult {
    let world = World::new().await?;
    let first = world.table("main.sales.raw", Uuid::new_v4()).await?;
    let sources = world
        .resolve(vec![dataset("main.sales.out", &["main.sales.raw"])])
        .await?;
    world.drop_table(first).await?;
    let error = refusal_of(world.hold(&sources).await?)?;
    assert_eq!(error.code(), ErrorCode::NotFound);

    let second = world.table("main.sales.raw", Uuid::new_v4()).await?;
    assert_ne!(first, second);
    let error = refusal_of(world.hold(&sources).await?)?;
    assert_eq!(error.code(), ErrorCode::NotFound);

    let mut nameless = sources;
    for source in &mut nameless {
        source.table_id = None;
    }
    let error = refusal_of(world.hold(&nameless).await?)?;
    assert_eq!(error.class(), Some(UNSUPPORTED));
    Ok(())
}

#[tokio::test]
async fn a_held_source_cannot_be_dropped_until_the_transaction_ends() -> TestResult {
    let world = World::new().await?;
    let raw = world.table("main.sales.raw", Uuid::new_v4()).await?;
    let sources = world
        .resolve(vec![dataset("main.sales.out", &["main.sales.raw"])])
        .await?;
    let mut holding = world.tx().await?;
    world
        .sources
        .hold(&mut holding, &world.subject, &sources)
        .await?;

    let mut other = world.tx().await?;
    let lock = "SELECT id FROM objects WHERE id = $1 FOR UPDATE SKIP LOCKED";
    let free: Option<Uuid> = sqlx::query_scalar(lock)
        .bind(raw)
        .fetch_optional(&mut *other)
        .await?;
    assert_eq!(free, None);
    holding.rollback().await?;
    let free: Option<Uuid> = sqlx::query_scalar(lock)
        .bind(raw)
        .fetch_optional(&mut *other)
        .await?;
    assert_eq!(free, Some(raw));
    Ok(())
}

#[tokio::test]
async fn a_name_is_taken_unless_it_is_free_or_this_pipelines_own() -> TestResult {
    let world = World::new().await?;
    let engine_id = Uuid::new_v4();
    world.table("main.sales.mine", engine_id).await?;
    world.table("main.sales.theirs", Uuid::new_v4()).await?;
    world.view("v").await?;
    let names = [
        "main.sales.free",
        "main.gone.out",
        "main.sales.mine",
        "main.sales.theirs",
        "main.sales.v",
    ];
    assert_eq!(
        world.taken(Some(engine_id), &names).await??,
        ["main.sales.theirs", "main.sales.v"]
    );
    // Before the first deploy no table is the pipeline's.
    assert_eq!(
        world.taken(None, &names).await??,
        ["main.sales.mine", "main.sales.theirs", "main.sales.v"]
    );
    let error = refusal_of(world.taken(None, &["mine"]).await?)?;
    assert_eq!(error.code(), ErrorCode::InvalidRequest);
    Ok(())
}

#[tokio::test]
async fn only_tables_that_the_caller_sees_are_visible() -> TestResult {
    let world = World::new().await?;
    world.table("main.sales.out", Uuid::new_v4()).await?;
    world.view("v").await?;
    // `cleaned` is the name of a temporary view.
    let names = [
        "cleaned",
        "main.sales.out",
        "main.sales.v",
        "main.sales.free",
    ];
    assert_eq!(
        world.visible(&world.caller, &names).await?,
        ["main.sales.out"]
    );
    let me = world.caller.principal_id;
    world.rules.set(me, Rights { sees: false, ..ALL })?;
    assert!(world.visible(&world.caller, &names).await?.is_empty());
    let stranger = Caller {
        org_id: world.subject.org_id,
        principal_id: Uuid::new_v4(),
    };
    assert!(world.visible(&stranger, &names).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn the_rights_on_a_table_are_the_callers_own() -> TestResult {
    let world = World::new().await?;
    let table_id = world.table("main.sales.out", Uuid::new_v4()).await?;
    let me = world.caller.principal_id;
    let cases = [(true, true), (true, false), (false, true), (false, false)];
    for (read, manage) in cases {
        world.rules.set(
            me,
            Rights {
                read,
                manage,
                ..ALL
            },
        )?;
        assert_eq!(
            world.rights(&world.caller, "main.sales.out").await?,
            Some(TableRights {
                table_id,
                browse: true,
                select: read,
                manage,
            })
        );
    }
    Ok(())
}

#[tokio::test]
async fn the_rows_of_a_table_are_its_last_commits_for_who_may_read_all_of_it() -> TestResult {
    let world = World::new().await?;
    let id = world.table("main.sales.out", Uuid::new_v4()).await?;
    let rows_of = async |caller: &Caller, table: Uuid| -> Result<Option<u64>, Box<dyn Error>> {
        let mut tx = world.tx().await?;
        Ok(world
            .tables
            .rows(&mut tx, caller, "main.sales.out", table)
            .await?)
    };
    let rows = async |caller: &Caller| rows_of(caller, id).await;
    assert_eq!(rows(&world.caller).await?, None, "no commit yet");
    // Rows, delete files, and whether the summary contradicts itself.
    for (seq, records, deletes, inconsistent, expected) in [
        (1_i64, 5_i64, 0_i64, false, Some(5)),
        (2, 6, 1, false, None),
        (3, 7, 0, true, None),
        (4, 8, 0, false, Some(8)),
    ] {
        let mut tx = world.tx().await?;
        sqlx::query(
            "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version, \
             total_records, total_delete_files, inconsistent) VALUES ($1, $2, $3, $4, $4, 2, $5, $6, $7)",
        )
        .bind(world.subject.org_id)
        .bind(world.subject.workspace_id)
        .bind(id)
        .bind(seq)
        .bind(records)
        .bind(deletes)
        .bind(inconsistent)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(rows(&world.caller).await?, expected, "commit {seq}");
    }
    let other = rows_of(&world.caller, Uuid::new_v4()).await?;
    assert_eq!(other, None, "the name is another table's");
    let me = world.caller.principal_id;
    world.rules.set(me, Rights { read: false, ..ALL })?;
    assert_eq!(rows(&world.caller).await?, None, "no right to read");
    world.rules.set(me, ALL)?;
    world.policy(id, "row_filter", "", &[]).await?;
    assert_eq!(rows(&world.caller).await?, None, "a filter limits them");
    Ok(())
}

#[tokio::test]
async fn a_hidden_table_answers_as_a_missing_one() -> TestResult {
    let world = World::new().await?;
    let id = world.table("main.sales.out", Uuid::new_v4()).await?;
    world.view("v").await?;
    let missing = [
        "main.sales.free",
        "main.none.out",
        "none.sales.out",
        "main.sales.v",
        "out",
        "",
    ];
    for name in missing {
        assert_eq!(world.rights(&world.caller, name).await?, None, "{name}");
    }
    let stranger = Caller {
        org_id: world.subject.org_id,
        principal_id: Uuid::new_v4(),
    };
    assert_eq!(world.rights(&stranger, "main.sales.out").await?, None);
    let me = world.caller.principal_id;
    world.rules.set(me, Rights { sees: false, ..ALL })?;
    assert_eq!(world.rights(&world.caller, "main.sales.out").await?, None);
    world.rules.set(me, ALL)?;
    world.drop_table(id).await?;
    assert_eq!(world.rights(&world.caller, "main.sales.out").await?, None);
    Ok(())
}

#[tokio::test]
async fn a_datasets_table_is_made_once_as_the_owner() -> TestResult {
    let world = World::new().await?;
    let engine_id = Uuid::new_v4();
    let made = world.table("main.sales.out", engine_id).await?;
    assert_eq!(world.table("main.sales.out", engine_id).await?, made);
    let mut tx = world.tx().await?;
    let owner: Uuid = sqlx::query_scalar("SELECT owner_id FROM objects WHERE id = $1")
        .bind(made)
        .fetch_one(&mut *tx)
        .await?;
    tx.rollback().await?;
    assert_eq!(owner, world.subject.owner);

    for (name, code) in [
        ("main.gone.out", ErrorCode::NotFound),
        ("out", ErrorCode::InvalidRequest),
    ] {
        let answer = world
            .tables
            .make(&world.subject, engine_id, &dataset(name, &[]))
            .await;
        assert_eq!(refusal_of(answer)?.code(), code, "{name}");
    }
    // Another pipeline's table of the same name is left as it is.
    let other = world
        .tables
        .make(
            &world.subject,
            Uuid::new_v4(),
            &dataset("main.sales.out", &[]),
        )
        .await;
    refusal_of(other)?;
    Ok(())
}

#[tokio::test]
async fn a_copy_makes_its_schemas_once_and_leaves_those_of_others() -> TestResult {
    use krishiv_platform_pipelines::pipelines::NAME_TAKEN;
    use krishiv_platform_pipelines::seams::CopyTargets;

    async fn make(
        world: &World,
        callers: &[Caller],
        subject: &Subject,
        catalog: &str,
        schema: &str,
    ) -> Result<Result<(), ApiError>, Box<dyn Error>> {
        let mut tx = world.tx().await?;
        let wanted = BTreeSet::from([(catalog.to_owned(), schema.to_owned())]);
        let made = CopyTargets::make(&world.tables, &mut tx, callers, subject, &wanted).await;
        if made.is_ok() {
            tx.commit().await?;
        } else {
            tx.rollback().await?;
        }
        Ok(made)
    }

    let world = World::new().await?;
    let (subject, caller) = (&world.subject, &world.caller);
    world.rules.set(
        world.caller.principal_id,
        Rights {
            create: false,
            ..ALL
        },
    )?;
    let error = refusal_of(
        make(
            &world,
            std::slice::from_ref(caller),
            subject,
            "main",
            "sales_asha",
        )
        .await?,
    )?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert!(error.message().contains("`main`"), "{}", error.message());

    // The owner of the copy must be able to make it too, whoever deploys.
    world.rules.set(world.caller.principal_id, ALL)?;
    let owner = Caller {
        principal_id: Uuid::new_v4(),
        ..*caller
    };
    world.rules.set(
        owner.principal_id,
        Rights {
            create: false,
            ..ALL
        },
    )?;
    let both = [*caller, owner];
    let error = refusal_of(make(&world, &both, subject, "main", "sales_asha").await?)?;
    assert_eq!(error.code(), ErrorCode::PermissionDenied);
    assert!(error.message().contains("its owner"), "{}", error.message());

    make(
        &world,
        std::slice::from_ref(caller),
        subject,
        "main",
        "sales_asha",
    )
    .await??;
    let mut tx = world.tx().await?;
    let row: (Uuid, Option<Uuid>) =
        sqlx::query_as("SELECT owner_id, copy_of FROM schemas WHERE name = 'sales_asha'")
            .fetch_one(&mut *tx)
            .await?;
    tx.rollback().await?;
    assert_eq!(row, (subject.owner, Some(subject.pipeline_id)));

    // Its own schema needs no right again.
    world.rules.set(
        world.caller.principal_id,
        Rights {
            create: false,
            ..ALL
        },
    )?;
    make(
        &world,
        std::slice::from_ref(caller),
        subject,
        "main",
        "sales_asha",
    )
    .await??;

    // Neither production's schema nor another copy's.
    let error = refusal_of(
        make(
            &world,
            std::slice::from_ref(caller),
            subject,
            "main",
            "sales",
        )
        .await?,
    )?;
    assert_eq!(error.class(), Some(NAME_TAKEN));
    let other = Subject {
        pipeline_id: Uuid::new_v4(),
        ..subject.clone()
    };
    let error = refusal_of(
        make(
            &world,
            std::slice::from_ref(caller),
            &other,
            "main",
            "sales_asha",
        )
        .await?,
    )?;
    assert_eq!(error.class(), Some(NAME_TAKEN));
    let error = refusal_of(
        make(
            &world,
            std::slice::from_ref(caller),
            subject,
            "gone",
            "sales_asha",
        )
        .await?,
    )?;
    assert_eq!(error.code(), ErrorCode::NotFound);
    Ok(())
}
