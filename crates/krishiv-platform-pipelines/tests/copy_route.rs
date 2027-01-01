// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `:copy` over a real store, with an engine that keeps the graphs and tables of each pipeline apart.

#[expect(
    dead_code,
    reason = "tests/pipelines.rs uses the helpers this file does not"
)]
mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::http::StatusCode;
use common::{Answer, Fallible, Scratch, Setup, Workspace, app, get, send};
use krishiv_platform_api::Caller;
use krishiv_platform_pipelines::pipelines::NAME_TAKEN;
use krishiv_platform_pipelines::project::Files;
use krishiv_platform_pipelines::rewrite::{NoParser, TableName};
use krishiv_platform_pipelines::seams::{
    CopyGraphs, CopyTargets, DatasetClass, DatasetColumn, DatasetKind, DeployAsk, Deployed, DryRun,
    Engine, Member, RegisteredGraph, SeamFuture, Source, Sources, Subject, TableRights, Tables,
    UsedName,
};
use krishiv_platform_pipelines::{COPY_OF_COPY, NOT_COPYABLE, NOT_DEPLOYED, NOTHING_TO_BUILD};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{ApiError, ErrorCode, PipelineId, PlatformId as _};
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use uuid::Uuid;

/// The graph of the source: each dataset with the one table that it reads.
const GRAPH: [(&str, &str); 3] = [
    ("main.sales.orders", "main.raw.orders"),
    ("main.sales.daily", "main.sales.orders"),
    ("main.sales.stock", "main.raw.stock"),
];

#[derive(Default)]
struct World {
    /// The datasets that a copy's files change.
    changed: BTreeSet<&'static str>,
    /// Datasets that run code of a person.
    code: BTreeSet<&'static str>,
    live: BTreeMap<Uuid, Deployed>,
    /// The graph that each copy registered last: its datasets and what they read.
    graphs: BTreeMap<Uuid, BTreeMap<String, BTreeSet<String>>>,
    /// That graph's definition, as the engine was sent it.
    sent: BTreeMap<Uuid, Vec<u8>>,
    /// The datasets that a copy's files leave out.
    removed: BTreeSet<&'static str>,
    /// The tables that a deploy made: the pipeline, the name, and the table's id.
    tables: BTreeMap<(Uuid, String), Uuid>,
    /// The schemas, with the copy that each is of. They stand outside the store's transactions, so only a bind makes
    /// one: that comes after the engine has the copy.
    schemas: BTreeMap<String, Option<Uuid>>,
    /// The tables that nobody may read.
    unreadable: BTreeSet<String>,
    /// The rows of the tables that nothing limits a reader on.
    rows: BTreeMap<String, u64>,
    /// The catalog that nobody may create a schema in.
    closed: Option<&'static str>,
    /// The person who may create no schema.
    closed_to: Option<Uuid>,
    refuses: bool,
    /// A deploy of a copy is at the gate: its plan is made, and nothing of it is bound.
    at_gate: bool,
    deploys: usize,
}

#[derive(Clone, Default)]
struct Twin {
    world: Arc<Mutex<World>>,
    /// Holds the deploys of copies until the test lets them go.
    gate: Option<Arc<Semaphore>>,
}

impl Twin {
    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, subject: &Subject, members: Vec<Member>) -> DryRun {
        let print = format!("{}-{}", subject.name, members.len());
        DryRun {
            graph: format!("graph-{print}"),
            fingerprint: print,
            compared_with: self
                .world()
                .live
                .get(&subject.pipeline_id)
                .map(|live| live.version),
            members,
        }
    }
}

fn member(name: &str, reads: Vec<String>, class: DatasetClass) -> Member {
    Member {
        name: name.to_owned(),
        kind: DatasetKind::MaterializedView,
        class,
        operators_match: true,
        reasons: Vec::new(),
        lints: Vec::new(),
        columns: vec![DatasetColumn {
            name: "id".to_owned(),
            data_type: json!("long"),
            doc: None,
        }],
        reads,
        user_code: false,
        check_actions: Vec::new(),
        checks: Vec::new(),
        auto_cdc: false,
        connections: Vec::new(),
    }
}

impl Engine for Twin {
    fn live<'a>(&'a self, subject: &'a Subject) -> SeamFuture<'a, Option<Deployed>> {
        Box::pin(async { Ok(self.world().live.get(&subject.pipeline_id).cloned()) })
    }

    fn dry_run<'a>(
        &'a self,
        _caller: &'a Caller,
        subject: &'a Subject,
        _files: &'a Files,
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(async {
            let members = GRAPH
                .iter()
                .map(|(name, read)| {
                    let world = self.world();
                    let class = if !world.live.contains_key(&subject.pipeline_id) {
                        DatasetClass::Added
                    } else if world.removed.contains(name) {
                        DatasetClass::Removed
                    } else if world.changed.contains(name) {
                        DatasetClass::DefinitionChanged
                    } else {
                        DatasetClass::Unchanged
                    };
                    let mut member = member(name, vec![(*read).to_owned()], class);
                    member.user_code = world.code.contains(name);
                    member
                })
                .collect();
            Ok(self.run(subject, members))
        })
    }

    fn deploy<'a>(&'a self, subject: &'a Subject, ask: &'a DeployAsk) -> SeamFuture<'a, Deployed> {
        Box::pin(async move {
            if let Some(gate) = &self.gate
                && self.world().graphs.contains_key(&subject.pipeline_id)
            {
                self.world().at_gate = true;
                if let Ok(permit) = gate.acquire().await {
                    permit.forget();
                }
            }
            let mut world = self.world();
            world.deploys += 1;
            if world.refuses {
                return Err(ApiError::new(ErrorCode::Conflict, "The engine refused it."));
            }
            let deployed = Deployed {
                engine_pipeline_id: Uuid::now_v7(),
                version: ask.parent.unwrap_or(0) + 1,
                fingerprint: ask.fingerprint.clone(),
                deploy_id: Some(ask.deploy_id),
            };
            world.live.insert(subject.pipeline_id, deployed.clone());
            Ok(deployed)
        })
    }
}

impl CopyGraphs for Twin {
    fn registered<'a>(
        &'a self,
        _caller: &'a Caller,
        _subject: &'a Subject,
        _graph: &'a str,
    ) -> SeamFuture<'a, RegisteredGraph> {
        Box::pin(async {
            let mut commands = vec![field(1, &[field(1, b"main"), field(2, b"sales")].concat())];
            for (name, read) in GRAPH {
                let output = [field(1, b"g"), field(2, name.as_bytes()), vec![3 << 3, 1]];
                commands.push(field(2, &output.concat()));
                let table = [
                    field(1, &[2 << 3, 7]),
                    field(2, &field(1, &field(1, read.as_bytes()))),
                ]
                .concat();
                let flow = [
                    field(1, b"g"),
                    field(2, name.as_bytes()),
                    field(3, name.as_bytes()),
                    field(7, &field(1, &table)),
                ];
                commands.push(field(3, &flow.concat()));
            }
            Ok(RegisteredGraph {
                commands,
                catalog: "main".to_owned(),
                schema: "sales".to_owned(),
            })
        })
    }

    fn register<'a>(
        &'a self,
        _caller: &'a Caller,
        subject: &'a Subject,
        commands: &'a [Vec<u8>],
    ) -> SeamFuture<'a, DryRun> {
        Box::pin(async move {
            let mut graph: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for command in commands {
                for (number, body) in fields(command).unwrap_or_default() {
                    let parts = fields(body).unwrap_or_default();
                    let text = |wanted: u32| {
                        parts
                            .iter()
                            .find(|(at, _)| *at == wanted)
                            .and_then(|(_, body)| table_of(body))
                    };
                    if number == 2
                        && let Some(name) = text(2)
                    {
                        graph.entry(name).or_default();
                    }
                    if number == 3
                        && let Some(name) = text(3)
                    {
                        let reads = graph.entry(name).or_default();
                        for (_, body) in parts.iter().filter(|(at, _)| *at == 7) {
                            tables_in(body, reads);
                        }
                    }
                }
            }
            let changed = self.world().changed.clone();
            let members = graph
                .iter()
                .map(|(name, reads)| {
                    let reads = reads.iter().cloned().collect();
                    let mut member = member(name, reads, DatasetClass::Added);
                    // A changed dataset has one column more, and its first in another type.
                    let table = name.rsplit('.').next();
                    if changed.iter().any(|of| of.rsplit('.').next() == table) {
                        member.columns[0].data_type = json!("string");
                        member.columns.push(DatasetColumn {
                            name: "note".to_owned(),
                            data_type: json!("string"),
                            doc: None,
                        });
                    }
                    member
                })
                .collect();
            {
                let mut world = self.world();
                world.sent.insert(subject.pipeline_id, commands.concat());
                world.graphs.insert(subject.pipeline_id, graph);
            }
            Ok(self.run(subject, members))
        })
    }
}

impl CopyTargets for Twin {
    fn make<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        callers: &'a [Caller],
        subject: &'a Subject,
        schemas: &'a BTreeSet<(String, String)>,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let mut world = self.world();
            let binds = world.live.contains_key(&subject.pipeline_id);
            for (catalog, schema) in schemas {
                let name = format!("{catalog}.{schema}");
                match world.schemas.get(&name) {
                    Some(of) if *of == Some(subject.pipeline_id) => {}
                    Some(_) => {
                        return Err(ApiError::new(ErrorCode::Conflict, "It is another's.")
                            .with_class(NAME_TAKEN, None));
                    }
                    None if world.closed == Some(catalog.as_str()) => {
                        return Err(ApiError::new(
                            ErrorCode::PermissionDenied,
                            format!("You may not create a schema in `{catalog}`."),
                        ));
                    }
                    None if callers
                        .iter()
                        .any(|by| world.closed_to == Some(by.principal_id)) =>
                    {
                        return Err(ApiError::new(
                            ErrorCode::PermissionDenied,
                            "One of them may not create a schema.",
                        ));
                    }
                    None if !binds => {}
                    None => {
                        world.schemas.insert(name, Some(subject.pipeline_id));
                    }
                }
            }
            Ok(())
        })
    }
}

impl Sources for Twin {
    fn resolve<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
        _run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn resolve_for_run<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<Source>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn used_names<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _run: &'a DryRun,
    ) -> SeamFuture<'a, Vec<UsedName>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn hold<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        _sources: &'a [Source],
    ) -> SeamFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

impl Tables for Twin {
    fn rights<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        full_name: &'a str,
    ) -> SeamFuture<'a, Option<TableRights>> {
        Box::pin(async move {
            let world = self.world();
            let known = world
                .tables
                .iter()
                .find(|((_, table), _)| table == full_name);
            Ok(known.map(|(_, id)| TableRights {
                table_id: *id,
                browse: true,
                select: !world.unreadable.contains(full_name),
                manage: false,
            }))
        })
    }

    fn taken<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        subject: &'a Subject,
        _engine_pipeline_id: Option<Uuid>,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async {
            let world = self.world();
            let mut others = names.to_vec();
            others.retain(|name| {
                world
                    .tables
                    .keys()
                    .any(|(of, table)| *of != subject.pipeline_id && table == name)
            });
            Ok(others)
        })
    }

    fn visible<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        _subject: &'a Subject,
        names: &'a [String],
    ) -> SeamFuture<'a, Vec<String>> {
        Box::pin(async { Ok(names.to_vec()) })
    }

    fn rows<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _caller: &'a Caller,
        full_name: &'a str,
        table_id: Uuid,
    ) -> SeamFuture<'a, Option<u64>> {
        Box::pin(async move {
            let world = self.world();
            let is_it = world
                .tables
                .iter()
                .any(|((_, name), id)| name == full_name && *id == table_id);
            Ok(world.rows.get(full_name).copied().filter(|_| is_it))
        })
    }

    fn make<'a>(
        &'a self,
        subject: &'a Subject,
        _engine_pipeline_id: Uuid,
        member: &'a Member,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async {
            let table = (subject.pipeline_id, member.name.clone());
            let mut world = self.world();
            Ok(*world.tables.entry(table).or_insert_with(Uuid::now_v7))
        })
    }
}

/// One length-delimited field of a protobuf message.
fn field(number: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![number << 3 | 2];
    let mut length = body.len();
    while length > 0x7f {
        out.push(u8::try_from(length & 0x7f).unwrap_or(0) | 0x80);
        length >>= 7;
    }
    out.push(u8::try_from(length).unwrap_or(0));
    out.extend_from_slice(body);
    out
}

fn varint(bytes: &mut &[u8]) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let (first, rest) = bytes.split_first()?;
        *bytes = rest;
        value |= u64::from(first & 0x7f) << shift;
        if first & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// The length-delimited fields of a message; `None` for bytes that are none.
fn fields(mut bytes: &[u8]) -> Option<Vec<(u32, &[u8])>> {
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let key = varint(&mut bytes)?;
        let number = u32::try_from(key >> 3).ok().filter(|number| *number > 0)?;
        let skip = match key & 7 {
            0 => {
                varint(&mut bytes)?;
                continue;
            }
            1 => 8,
            2 => usize::try_from(varint(&mut bytes)?).ok()?,
            5 => 4,
            _ => return None,
        };
        let (body, rest) = bytes.split_at_checked(skip)?;
        bytes = rest;
        if key & 7 == 2 {
            found.push((number, body));
        }
    }
    Some(found)
}

fn table_of(body: &[u8]) -> Option<String> {
    let name = TableName::parse(std::str::from_utf8(body).ok()?)?;
    Some(name.to_string().replace('`', ""))
}

fn tables_in(body: &[u8], found: &mut BTreeSet<String>) {
    if let Some(name) = table_of(body) {
        found.insert(name);
        return;
    }
    for (_, inner) in fields(body).unwrap_or_default() {
        tables_in(inner, found);
    }
}

/// A workspace where `orders` runs, and a person who may copy it.
struct Orders {
    db: TestDb,
    place: Workspace,
    source: String,
    owner: Caller,
    asha: Caller,
    twin: Twin,
}

const READER: &[&str] = &["read"];

/// Who may copy a pipeline of somebody else.
const EDITOR: &[&str] = &["read", "write"];

impl Orders {
    async fn deployed() -> Fallible<Self> {
        let orders = Self::made(Twin::default()).await?;
        let answer = send(
            &orders.app(orders.owner)?,
            "POST",
            &orders.at(&orders.source, ":deploy"),
            Some(&json!({})),
        )
        .await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        Ok(orders)
    }

    async fn made(twin: Twin) -> Fallible<Self> {
        let db = TestDb::new().await?;
        let place = Workspace::make(&db, "w").await?;
        let (owner, asha) = (place.person(), place.person());
        let mut tx = db.store.organization(place.org).await?;
        for (caller, name) in [(owner, "Omar"), (asha, "Asha Rao")] {
            sqlx::query(
                "INSERT INTO principals (org_id, id, kind, name, name_key) \
                 VALUES ($1, $2, 'service', $3, lower($3))",
            )
            .bind(place.org)
            .bind(caller.principal_id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        let mut orders = Self {
            db,
            place,
            source: String::new(),
            owner,
            asha,
            twin,
        };
        let answer = send(
            &orders.app(owner)?,
            "POST",
            &place.path(""),
            Some(&json!({ "name": "orders" })),
        )
        .await?;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        orders.source = answer.text("id")?;
        Ok(orders)
    }

    fn app(&self, caller: Caller) -> Fallible<Router> {
        self.app_of(caller, EDITOR)
    }

    fn app_of(&self, caller: Caller, holds: &'static [&'static str]) -> Fallible<Router> {
        let twin = Arc::new(self.twin.clone());
        app(
            &self.db,
            caller,
            Setup {
                holds,
                deploys: Some((twin.clone(), twin.clone(), twin.clone())),
                copies: Some(Arc::<Scratch>::default()),
                copying: Some((twin.clone(), Arc::new(NoParser), twin)),
                ..Setup::default()
            },
        )
    }

    fn at(&self, pipeline: &str, rest: &str) -> String {
        self.place.path(&format!("/{pipeline}{rest}"))
    }

    async fn copy(&self, caller: Caller, body: &Value) -> Fallible<Answer> {
        let at = self.at(&self.source, ":copy");
        send(&self.app(caller)?, "POST", &at, Some(body)).await
    }

    /// The state and the error of the newest operation, once it has ended.
    async fn ended(&self) -> Fallible<String> {
        for _ in 0..600 {
            let found = self
                .place
                .texts(
                    &self.db,
                    "SELECT state || ' ' || coalesce(error ->> 'message', '-') FROM operations \
                     ORDER BY created_at DESC, id DESC LIMIT 1",
                )
                .await?;
            if let Some(state) = found.first()
                && !state.starts_with("pending")
                && !state.starts_with("running")
            {
                return Ok(state.clone());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the operation did not end".into())
    }

    /// The one copy: its row's id and its label.
    async fn row(&self) -> Fallible<(Uuid, String)> {
        let rows = self
            .place
            .texts(
                &self.db,
                "SELECT id || ' ' || copy_label FROM pipelines WHERE copy_of IS NOT NULL",
            )
            .await?;
        let [row] = rows.as_slice() else {
            return Err(format!("not one copy: {rows:?}").into());
        };
        let (id, label) = row.split_once(' ').ok_or("no label")?;
        Ok((id.parse()?, label.to_owned()))
    }

    /// What the copy's graph builds and reads, with the copy's schema written as `COPY`.
    async fn graph(&self) -> Fallible<Vec<String>> {
        let (id, label) = self.row().await?;
        let world = self.twin.world();
        let graph = world.graphs.get(&id).ok_or("no graph of the copy")?;
        let schema = world
            .schemas
            .iter()
            .find(|(_, of)| **of == Some(id))
            .map(|(name, _)| name.clone())
            .ok_or("no schema of the copy")?;
        assert!(
            schema.starts_with(&format!("main.sales_{label}_")),
            "{schema}"
        );
        Ok(graph
            .iter()
            .map(|(name, reads)| {
                let reads: Vec<&str> = reads.iter().map(String::as_str).collect();
                format!("{name} <- {}", reads.join(", ")).replace(&schema, "COPY")
            })
            .collect())
    }
}

fn mine() -> Value {
    json!({ "isolate": "per-user" })
}

#[tokio::test]
async fn a_copy_builds_the_chosen_datasets_in_its_own_schema() -> Fallible {
    let orders = Orders::deployed().await?;
    let answer = orders
        .copy(
            orders.asha,
            &json!({ "isolate": "per-user", "select": ["main.sales.orders+"] }),
        )
        .await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert!(
        answer
            .location
            .is_some_and(|at| at.contains("/operations/"))
    );
    assert_eq!(orders.ended().await?, "succeeded -");
    assert_eq!(
        orders.graph().await?,
        [
            "COPY.daily <- COPY.orders",
            "COPY.orders <- main.raw.orders"
        ]
    );
    // Production's tables are its own still.
    let (copy, _) = orders.row().await?;
    let world = orders.twin.world();
    let own: Vec<&String> = world
        .tables
        .keys()
        .filter(|(of, _)| *of == copy)
        .map(|(_, table)| table)
        .collect();
    assert_eq!(own.len(), 2, "{own:?}");
    assert!(own.iter().all(|table| !table.starts_with("main.sales.")));
    Ok(())
}

#[tokio::test]
async fn a_dataset_without_its_readers_is_built_alone_and_reads_production() -> Fallible {
    let orders = Orders::deployed().await?;
    let ask = json!({ "isolate": "per-user", "select": ["daily"] });
    orders.copy(orders.asha, &ask).await?;
    assert_eq!(orders.ended().await?, "succeeded -");
    assert_eq!(orders.graph().await?, ["COPY.daily <- main.sales.orders"]);
    Ok(())
}

#[tokio::test]
async fn a_copy_of_the_changes_builds_them_when_it_is_deployed() -> Fallible {
    let orders = Orders::deployed().await?;
    let deploys = orders.twin.world().deploys;
    let answer = orders.copy(orders.asha, &mine()).await?;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    assert_eq!(answer.text("state")?, "succeeded");
    assert_eq!(orders.twin.world().deploys, deploys, "nothing differs yet");

    let listed = get(
        &orders.app(orders.asha)?,
        &orders.at(&orders.source, "/copies"),
    )
    .await?;
    let copy = listed.body["items"][0]["id"]
        .as_str()
        .ok_or("no copy")?
        .to_owned();
    let deploy = orders.at(&copy, ":deploy");
    let app = orders.app(orders.asha)?;
    let nothing = send(&app, "POST", &deploy, Some(&json!({}))).await?;
    assert_eq!(nothing.class(), NOTHING_TO_BUILD, "{}", nothing.body);

    orders.twin.world().changed.insert("main.sales.orders");
    let done = send(&app, "POST", &deploy, Some(&json!({}))).await?;
    assert_eq!(done.status, StatusCode::OK, "{}", done.body);
    assert_eq!(
        orders.graph().await?,
        [
            "COPY.daily <- COPY.orders",
            "COPY.orders <- main.raw.orders"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_repeat_answers_the_copy_or_its_running_build() -> Fallible {
    let mut orders = Orders::deployed().await?;
    let gate = Arc::new(Semaphore::new(0));
    orders.twin.gate = Some(gate.clone());
    let all = json!({ "isolate": "per-user", "full": true });
    // Two calls at once make one copy, and one build.
    let (one, two) = tokio::join!(
        orders.copy(orders.asha, &all),
        orders.copy(orders.asha, &all)
    );
    let (one, two) = (one?, two?);
    assert_eq!(one.status, StatusCode::ACCEPTED, "{}", one.body);
    assert_eq!(two.status, StatusCode::ACCEPTED, "{}", two.body);
    assert_eq!(one.text("id")?, two.text("id")?);
    let deploys = orders.twin.world().deploys;
    gate.add_permits(10);
    assert_eq!(orders.ended().await?, "succeeded -");
    assert_eq!(orders.twin.world().deploys, deploys + 1);

    // The lock goes a moment after the operation ends.
    for _ in 0..100 {
        let again = orders.copy(orders.asha, &all).await?;
        if again.status == StatusCode::OK {
            assert_eq!(
                again.body["name"].as_str(),
                Some(copy_name(&orders).await?.as_str())
            );
            assert_eq!(orders.twin.world().deploys, deploys + 1);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("a finished copy is still answered as a build".into())
}

async fn copy_name(orders: &Orders) -> Fallible<String> {
    let (_, label) = orders.row().await?;
    Ok(format!("orders_{label}"))
}

#[tokio::test]
async fn a_failed_build_says_why_and_the_next_call_builds_again() -> Fallible {
    let orders = Orders::deployed().await?;
    orders.twin.world().refuses = true;
    let all = json!({ "isolate": "per-user", "full": true });
    orders.copy(orders.asha, &all).await?;
    let state = orders.ended().await?;
    assert!(state.starts_with("failed "), "{state}");

    orders.twin.world().refuses = false;
    for _ in 0..100 {
        orders.copy(orders.asha, &all).await?;
        if orders.ended().await? == "succeeded -" {
            assert_eq!(orders.graph().await?.len(), 3);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("the copy was not built again".into())
}

#[tokio::test]
async fn an_operation_that_a_stopped_server_left_is_ended_and_built_again() -> Fallible {
    let orders = Orders::deployed().await?;
    let all = json!({ "isolate": "per-user", "full": true });
    orders.copy(orders.asha, &all).await?;
    assert_eq!(orders.ended().await?, "succeeded -");
    let mut tx = orders
        .db
        .store
        .workspace(orders.place.org, orders.place.ws)
        .await?;
    // The state that a server leaves that stops while it builds.
    sqlx::query("UPDATE operations SET state = 'running', result_type = NULL, result_id = NULL, finished_at = NULL")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    for _ in 0..100 {
        let again = orders.copy(orders.asha, &all).await?;
        assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
        let states = orders
            .place
            .texts(
                &orders.db,
                "SELECT coalesce(error ->> 'message', '-') FROM operations ORDER BY created_at, id",
            )
            .await?;
        if states.len() > 1 {
            assert_eq!(states[0], "The server stopped before the copy was built.");
            assert_eq!(orders.ended().await?, "succeeded -");
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("the operation stayed open".into())
}

#[tokio::test]
async fn a_sample_changes_what_a_copy_reads_and_marks_it() -> Fallible {
    let orders = Orders::deployed().await?;
    let whole = json!({ "isolate": "per-user", "full": true });
    let part = json!({ "isolate": "per-user", "full": true, "sample": 5 });
    orders.copy(orders.asha, &whole).await?;
    assert_eq!(orders.ended().await?, "succeeded -");
    orders.copy(orders.owner, &part).await?;
    assert_eq!(orders.ended().await?, "succeeded -");
    let marks = orders
        .place
        .texts(
            &orders.db,
            "SELECT coalesce(sampled ->> 'percent', '-') FROM pipelines WHERE copy_of IS NOT NULL \
             ORDER BY created_at",
        )
        .await?;
    assert_eq!(marks, ["-", "5.0"]);
    let ids: Vec<Uuid> = orders
        .place
        .texts(
            &orders.db,
            "SELECT id::text FROM pipelines WHERE copy_of IS NOT NULL ORDER BY created_at",
        )
        .await?
        .iter()
        .map(|id| id.parse())
        .collect::<Result<_, _>>()?;
    // The part of the rows that the filter below each read of production keeps.
    let part = 0.05_f64.to_le_bytes();
    let world = orders.twin.world();
    let sampled = |id: &Uuid| {
        let sent = world.sent.get(id);
        sent.map(|sent| sent.windows(part.len()).any(|bytes| bytes == part))
    };
    assert_eq!(
        ids.iter().map(sampled).collect::<Vec<_>>(),
        [Some(false), Some(true)],
        "only the sampled copy reads a part"
    );
    Ok(())
}

#[tokio::test]
async fn what_cannot_be_built_apart_is_refused_before_anything_is_written() -> Fallible {
    let orders = Orders::deployed().await?;
    orders.twin.world().code.insert("main.sales.stock");
    let all = json!({ "isolate": "per-user", "full": true });
    orders.copy(orders.asha, &all).await?;
    let state = orders.ended().await?;
    assert!(
        state.starts_with("failed ") && state.contains("main.sales.stock"),
        "{state}"
    );
    let class = orders
        .place
        .texts(
            &orders.db,
            "SELECT coalesce(error ->> 'class', '-') FROM operations",
        )
        .await?;
    assert_eq!(class, [NOT_COPYABLE]);
    assert!(orders.twin.world().schemas.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_copy_needs_the_right_to_make_its_schema_and_takes_no_others() -> Fallible {
    let orders = Orders::deployed().await?;
    let deploys = orders.twin.world().deploys;
    orders.twin.world().closed = Some("main");
    let all = json!({ "isolate": "per-user", "full": true });
    orders.copy(orders.asha, &all).await?;
    let state = orders.ended().await?;
    assert_eq!(state, "failed You may not create a schema in `main`.");
    assert_eq!(orders.twin.world().deploys, deploys);

    // A schema of that name that somebody else made.
    let (id, _) = orders.row().await?;
    {
        let mut world = orders.twin.world();
        world.closed = None;
        let name = world
            .graphs
            .get(&id)
            .and_then(|graph| graph.keys().next())
            .and_then(|table| table.rsplit_once('.'))
            .map(|(schema, _)| schema.to_owned())
            .ok_or("no graph")?;
        world.schemas.insert(name, None);
    }
    for _ in 0..100 {
        orders.copy(orders.asha, &all).await?;
        if orders.ended().await? == "failed It is another's." {
            assert_eq!(orders.twin.world().deploys, deploys);
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Err("another's schema was not refused".into())
}

#[tokio::test]
async fn who_may_only_read_a_pipeline_makes_no_copy_of_it() -> Fallible {
    let orders = Orders::deployed().await?;
    let at = orders.at(&orders.source, ":copy");
    for (holds, status) in [
        (READER, StatusCode::FORBIDDEN),
        (&[], StatusCode::NOT_FOUND),
    ] {
        let app = orders.app_of(orders.asha, holds)?;
        let refused = send(&app, "POST", &at, Some(&mine())).await?;
        assert_eq!(refused.status, status, "{}", refused.body);
    }
    let copies = "SELECT id::text FROM pipelines WHERE copy_of IS NOT NULL";
    let made = orders.place.texts(&orders.db, copies).await?;
    assert!(made.is_empty(), "{made:?}");

    // An owner needs no verb, and `manage` does as well as `write`.
    for (caller, holds) in [
        (orders.owner, &[] as &[&str]),
        (orders.asha, &["read", "manage"]),
    ] {
        let app = orders.app_of(caller, holds)?;
        let answer = send(&app, "POST", &at, Some(&mine())).await?;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
    }
    Ok(())
}

#[tokio::test]
async fn a_right_that_goes_while_the_copy_is_deployed_makes_no_schema() -> Fallible {
    let mut orders = Orders::deployed().await?;
    let gate = Arc::new(Semaphore::new(0));
    orders.twin.gate = Some(gate.clone());
    let deploys = orders.twin.world().deploys;
    let all = json!({ "isolate": "per-user", "full": true });
    orders.copy(orders.asha, &all).await?;
    for _ in 0..600 {
        if orders.twin.world().at_gate {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(orders.twin.world().at_gate, "the plan was allowed");
    orders.twin.world().closed = Some("main");
    gate.add_permits(10);
    assert_eq!(
        orders.ended().await?,
        "failed You may not create a schema in `main`."
    );
    let (copy, _) = orders.row().await?;
    let world = orders.twin.world();
    assert_eq!(world.deploys, deploys + 1, "the engine had it already");
    assert!(world.schemas.is_empty(), "{:?}", world.schemas);
    assert!(world.tables.keys().all(|(of, _)| *of != copy));
    Ok(())
}

#[tokio::test]
async fn a_schema_of_a_copy_needs_the_right_of_who_deploys_and_of_its_owner() -> Fallible {
    for owner_loses_it in [true, false] {
        let mut orders = Orders::deployed().await?;
        let gate = Arc::new(Semaphore::new(0));
        orders.twin.gate = Some(gate.clone());
        orders.copy(orders.asha, &mine()).await?;
        assert_eq!(orders.ended().await?, "succeeded -");
        let (id, _) = orders.row().await?;
        orders.twin.world().changed.insert("main.sales.daily");

        // Omar deploys the copy that Asha owns. The right goes when the plan was allowed.
        let admin = orders.app_of(orders.owner, &["read", "manage"])?;
        let at = orders.at(&PipelineId::from_uuid(id).to_string(), ":deploy");
        let loser = if owner_loses_it {
            orders.asha
        } else {
            orders.owner
        };
        let nothing = json!({});
        let (refused, planned) = tokio::join!(send(&admin, "POST", &at, Some(&nothing)), async {
            for _ in 0..600 {
                if orders.twin.world().at_gate {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            let mut world = orders.twin.world();
            world.closed_to = Some(loser.principal_id);
            gate.add_permits(10);
            world.at_gate
        });
        assert!(planned, "the plan was allowed");
        let refused = refused?;
        assert_eq!(refused.status, StatusCode::FORBIDDEN, "{}", refused.body);
        let world = orders.twin.world();
        assert!(world.schemas.is_empty(), "{:?}", world.schemas);
        assert!(world.tables.keys().all(|(of, _)| *of != id));
    }
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_never_ended_does_not_come_back_with_its_copy() -> Fallible {
    // Before and after another deploy took its place.
    for left in [
        "UPDATE pipeline_versions SET state = 'pending', deploy_step = 3, deploy_ended_at = NULL WHERE state = 'live' \
         AND pipeline_id = $1",
        "UPDATE pipeline_versions SET state = 'superseded', deploy_step = 4 WHERE state = 'live' AND pipeline_id = $1",
    ] {
        let orders = Orders::deployed().await?;
        orders.copy(orders.asha, &mine()).await?;
        assert_eq!(orders.ended().await?, "succeeded -");
        let (id, _) = orders.row().await?;
        let copy = PipelineId::from_uuid(id).to_string();
        orders.twin.world().changed.insert("main.sales.daily");
        orders.deploy(&copy).await?;
        orders.sql(left, id).await?;

        let app = orders.app(orders.asha)?;
        let gone = send(&app, "DELETE", &orders.at(&copy, ""), None).await?;
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
        orders.copy(orders.asha, &mine()).await?;
        assert_eq!(orders.ended().await?, "succeeded -");
        assert_eq!(orders.standing().await?, ["- 0"]);

        orders.twin.world().refuses = true;
        let refused = orders.refused_deploy(&app, &copy).await?;
        assert_eq!(refused, "The engine refused it.");
        assert_eq!(orders.standing().await?, ["- 0"], "{left}");
    }
    Ok(())
}

#[tokio::test]
async fn a_copy_that_was_paused_or_has_triggers_comes_back_paused() -> Fallible {
    for paused in [true, false] {
        let orders = Orders::deployed().await?;
        orders.copy(orders.asha, &mine()).await?;
        assert_eq!(orders.ended().await?, "succeeded -");
        let (id, _) = orders.row().await?;
        let copy = PipelineId::from_uuid(id).to_string();
        orders.twin.world().changed.insert("main.sales.daily");
        orders.deploy(&copy).await?;
        orders
            .sql(
                if paused {
                    "UPDATE pipelines SET engine_state = 'paused' WHERE id = $1"
                } else {
                    "INSERT INTO pipeline_triggers (org_id, workspace_id, id, pipeline_id, kind, spec, created_by) \
                     SELECT org_id, workspace_id, gen_random_uuid(), id, 'target_lag', \
                     '{\"seconds\": 86400}', owner_principal FROM pipelines \
                     WHERE id = $1"
                },
                id,
            )
            .await?;
        let app = orders.app(orders.asha)?;
        let gone = send(&app, "DELETE", &orders.at(&copy, ""), None).await?;
        assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
        orders.copy(orders.asha, &mine()).await?;
        assert_eq!(orders.ended().await?, "succeeded -");
        assert_eq!(orders.standing().await?, ["paused 0"]);

        // There is nothing to run yet, and its deploy starts nothing.
        let early = send(&app, "POST", &orders.at(&copy, ":resume"), None).await?;
        assert_eq!(early.class(), NOT_DEPLOYED, "{}", early.body);
        orders.deploy(&copy).await?;
        assert_eq!(orders.standing().await?, ["paused 1"]);
        let resumed = send(&app, "POST", &orders.at(&copy, ":resume"), None).await?;
        assert_eq!(resumed.status, StatusCode::OK, "{}", resumed.body);
        assert_eq!(orders.standing().await?, ["active 1"]);
    }
    Ok(())
}

#[tokio::test]
async fn a_deleted_copy_that_is_made_again_has_nothing_deployed() -> Fallible {
    let orders = Orders::deployed().await?;
    // A copy that chose no datasets, deployed by hand: one that chose some is built again when it comes back.
    let first = orders.copy(orders.asha, &mine()).await?;
    assert_eq!(first.status, StatusCode::ACCEPTED, "{}", first.body);
    assert_eq!(orders.ended().await?, "succeeded -");
    let (id, _) = orders.row().await?;
    let copy = PipelineId::from_uuid(id).to_string();
    let app = orders.app(orders.asha)?;
    orders.twin.world().changed.insert("main.sales.daily");
    orders.deploy(&copy).await?;
    assert_eq!(orders.standing().await?, ["active 1"]);

    let gone = send(&app, "DELETE", &orders.at(&copy, ""), None).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);

    // Its files are production's again, so there is nothing to build.
    orders.twin.world().changed.clear();
    let again = orders.copy(orders.asha, &mine()).await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    assert_eq!(orders.ended().await?, "succeeded -");
    assert_eq!(orders.row().await?.0, id, "the same one");
    assert_eq!(orders.standing().await?, ["- 0"]);
    let diff = get(&app, &orders.at(&copy, "/diff")).await?;
    assert_eq!(diff.class(), NOT_DEPLOYED, "{}", diff.body);

    // A deploy goes on from the version that the engine still has.
    orders.twin.world().changed.insert("main.sales.daily");
    orders.deploy(&copy).await?;
    let diff = orders.diff(&copy).await?;
    assert!(names(&diff).contains(&"main.sales.daily"), "{diff}");
    Ok(())
}

#[tokio::test]
async fn a_call_that_asks_wrongly_makes_no_copy() -> Fallible {
    let orders = Orders::made(Twin::default()).await?;
    let early = orders.copy(orders.asha, &mine()).await?;
    assert_eq!(early.class(), NOT_DEPLOYED, "{}", early.body);

    let orders = Orders::deployed().await?;
    for body in [
        json!({}),
        json!({ "isolate": "per-pr" }),
        json!({ "isolate": "per-user", "since": "2026-12-01T00:00:00Z" }),
        json!({ "isolate": "per-user", "sample": 0 }),
        json!({ "isolate": "per-user", "sample": 100 }),
        json!({ "isolate": "per-user", "select": ["+"] }),
        json!({ "isolate": "per-user", "select": ["a\u{0}"] }),
        json!({ "isolate": "per-user", "select": ["daily"], "full": true }),
    ] {
        let answer = orders.copy(orders.asha, &body).await?;
        assert_eq!(
            answer.status,
            StatusCode::BAD_REQUEST,
            "{body}: {}",
            answer.body
        );
    }
    let count = orders
        .place
        .texts(
            &orders.db,
            "SELECT count(*)::text FROM pipelines WHERE copy_of IS NOT NULL",
        )
        .await?;
    assert_eq!(count, ["0"]);
    Ok(())
}

#[tokio::test]
async fn a_copy_is_not_copied() -> Fallible {
    let orders = Orders::deployed().await?;
    orders.copy(orders.asha, &mine()).await?;
    let listed = get(
        &orders.app(orders.asha)?,
        &orders.at(&orders.source, "/copies"),
    )
    .await?;
    let copy = listed.body["items"][0]["id"].as_str().ok_or("no copy")?;
    let answer = send(
        &orders.app(orders.asha)?,
        "POST",
        &orders.at(copy, ":copy"),
        Some(&mine()),
    )
    .await?;
    assert_eq!(answer.class(), COPY_OF_COPY, "{}", answer.body);
    Ok(())
}

impl Orders {
    /// A deployed copy whose files change `orders`; it builds `daily` too, which reads that. Answers its id and the
    /// name of its schema.
    async fn changed(&self, more: &Value) -> Fallible<(String, String)> {
        self.twin.world().changed.insert("main.sales.orders");
        let mut body = json!({ "isolate": "per-user", "select": ["main.sales.orders+"] });
        if let (Some(body), Some(more)) = (body.as_object_mut(), more.as_object()) {
            body.extend(more.clone());
        }
        let answer = self.copy(self.asha, &body).await?;
        assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.body);
        assert_eq!(self.ended().await?, "succeeded -");
        let listed = get(&self.app(self.asha)?, &self.at(&self.source, "/copies")).await?;
        let copy = listed.body["items"][0]["id"].as_str().ok_or("no copy")?;
        let world = self.twin.world();
        let schema = world
            .schemas
            .iter()
            .find(|(_, of)| of.is_some())
            .map(|(name, _)| name.clone())
            .ok_or("no schema of the copy")?;
        Ok((copy.to_owned(), schema))
    }

    /// Deploys the copy, as soon as the server is done with it.
    async fn deploy(&self, copy: &str) -> Fallible<()> {
        let app = self.app(self.asha)?;
        for _ in 0..100 {
            let at = self.at(copy, ":deploy");
            let done = send(&app, "POST", &at, Some(&json!({}))).await?;
            if done.status == StatusCode::OK {
                return Ok(());
            }
            assert_eq!(done.status, StatusCode::CONFLICT, "{}", done.body);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the copy was not deployed".into())
    }

    /// Deploys the copy as soon as the server is done with it, and answers why the engine refused it.
    async fn refused_deploy(&self, app: &Router, copy: &str) -> Fallible<String> {
        let deploys = self.twin.world().deploys;
        for _ in 0..100 {
            let at = self.at(copy, ":deploy");
            let answer = send(app, "POST", &at, Some(&json!({}))).await?;
            assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
            if self.twin.world().deploys > deploys {
                return Ok(answer.message().to_owned());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err("the engine was not asked".into())
    }

    /// Changes one row, or the rows of one pipeline.
    async fn sql(&self, statement: &'static str, id: Uuid) -> Fallible {
        let mut tx = self
            .db
            .store
            .workspace(self.place.org, self.place.ws)
            .await?;
        let done = sqlx::query(statement).bind(id).execute(&mut *tx).await?;
        assert!(done.rows_affected() > 0, "{statement}");
        tx.commit().await?;
        Ok(())
    }

    /// The engine's state of the copy, and how many of its versions count as deployed.
    async fn standing(&self) -> Fallible<Vec<String>> {
        self.place
            .texts(
                &self.db,
                "SELECT coalesce(p.engine_state, '-') || ' ' || count(v.id) FROM pipelines p \
                 LEFT JOIN pipeline_versions v ON v.pipeline_id = p.id AND v.state IN ('pending', 'live', 'diverged') \
                 WHERE p.copy_of IS NOT NULL GROUP BY p.id, p.engine_state",
            )
            .await
    }

    async fn diff(&self, copy: &str) -> Fallible<Value> {
        let answer = get(&self.app(self.asha)?, &self.at(copy, "/diff")).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(
            answer.body["note"],
            "Datasets you may not read are not listed."
        );
        Ok(answer.body)
    }
}

fn names(diff: &Value) -> Vec<&str> {
    diff["datasets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|dataset| dataset["name"].as_str())
        .collect()
}

#[tokio::test]
async fn a_diff_says_what_changed_and_counts_the_rows_of_both_sides() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, schema) = orders.changed(&json!({})).await?;
    {
        let mut world = orders.twin.world();
        world.rows.insert(format!("{schema}.orders"), 7);
        world.rows.insert("main.sales.orders".to_owned(), 9);
        // Only one side of `daily` has a count: a filter limits the reader on the other.
        world.rows.insert(format!("{schema}.daily"), 3);
    }
    let diff = orders.diff(&copy).await?;
    assert_eq!(diff["of"], orders.source.as_str());
    assert_eq!(diff["production_moved"], false);
    assert_eq!(
        diff["datasets"],
        json!([
            {
                "name": "main.sales.daily",
                "copy": format!("{schema}.daily"),
                "change": "unchanged",
                "columns": [],
            },
            {
                "name": "main.sales.orders",
                "copy": format!("{schema}.orders"),
                "change": "definition_changed",
                "columns": [
                    { "name": "id", "change": "type_changed", "copy_type": "string", "production_type": "long" },
                    { "name": "note", "change": "added", "copy_type": "string" },
                ],
                "rows": { "copy": 7, "production": 9 },
            },
        ])
    );

    let mut tx = orders
        .db
        .store
        .workspace(orders.place.org, orders.place.ws)
        .await?;
    sqlx::query(
        "UPDATE pipeline_versions SET engine_version = (engine_version::bigint + 1)::text WHERE state = 'live' \
         AND pipeline_id IN (SELECT id FROM pipelines WHERE copy_of IS NULL)",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    assert_eq!(orders.diff(&copy).await?["production_moved"], true);
    Ok(())
}

#[tokio::test]
async fn a_diff_lists_a_dataset_only_for_who_may_read_both_its_tables() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, schema) = orders.changed(&json!({})).await?;
    let both = ["main.sales.daily", "main.sales.orders"];
    assert_eq!(names(&orders.diff(&copy).await?), both);
    for hidden in ["main.sales.orders".to_owned(), format!("{schema}.orders")] {
        orders.twin.world().unreadable = BTreeSet::from([hidden.clone()]);
        let diff = orders.diff(&copy).await?;
        assert_eq!(names(&diff), ["main.sales.daily"], "without {hidden}");
        assert!(!diff.to_string().contains("sales.orders"), "{diff}");
    }
    Ok(())
}

#[tokio::test]
async fn a_diff_leaves_out_a_dataset_whose_name_is_another_table_by_now() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, schema) = orders.changed(&json!({})).await?;
    for name in ["main.sales.orders".to_owned(), format!("{schema}.orders")] {
        let was = {
            let mut world = orders.twin.world();
            world.rows.insert(name.clone(), 5);
            let table = world
                .tables
                .iter_mut()
                .find(|((_, table), _)| *table == name);
            let (_, id) = table.ok_or("no such table")?;
            std::mem::replace(id, Uuid::now_v7())
        };
        let diff = orders.diff(&copy).await?;
        assert_eq!(names(&diff), ["main.sales.daily"], "{name} was replaced");
        let mut world = orders.twin.world();
        for ((_, table), id) in &mut world.tables {
            if *table == name {
                *id = was;
            }
        }
    }
    assert_eq!(names(&orders.diff(&copy).await?).len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_diff_compares_the_tables_of_the_live_version_while_another_deploy_is_open() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, schema) = orders.changed(&json!({})).await?;
    let id = copy.parse::<PipelineId>()?.as_uuid();
    let table = (id, format!("{schema}.orders"));
    orders.twin.world().rows.insert(table.1.clone(), 5);
    orders
        .twin
        .world()
        .rows
        .insert("main.sales.orders".to_owned(), 5);

    // A deploy bound another table for the dataset, and is not live yet. The name still is the live one's.
    let bound = "UPDATE pipeline_datasets SET table_id = gen_random_uuid() WHERE pipeline_id = $1 \
                 AND name LIKE '%.orders'";
    orders.sql(bound, id).await?;
    let both = ["main.sales.daily", "main.sales.orders"];
    assert_eq!(names(&orders.diff(&copy).await?), both);

    // Now the name is the new table, which the live version never wrote.
    orders
        .twin
        .world()
        .tables
        .insert(table.clone(), Uuid::now_v7());
    assert_eq!(names(&orders.diff(&copy).await?), ["main.sales.daily"]);

    // It counts once its deploy is live.
    orders.deploy(&copy).await?;
    assert_eq!(names(&orders.diff(&copy).await?), both);
    Ok(())
}

#[tokio::test]
async fn a_diff_lists_a_dataset_that_the_copy_leaves_out() -> Fallible {
    let orders = Orders::deployed().await?;
    orders.twin.world().removed.insert("main.sales.stock");
    let (copy, _) = orders.changed(&json!({})).await?;
    let diff = orders.diff(&copy).await?;
    assert_eq!(
        names(&diff),
        ["main.sales.daily", "main.sales.orders", "main.sales.stock"]
    );
    let gone = &diff["datasets"][2];
    assert_eq!(gone["change"], "removed", "{gone}");
    assert!(gone.get("copy").is_none(), "{gone}");
    Ok(())
}

#[tokio::test]
async fn a_diff_of_a_sampled_copy_has_no_row_counts() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, schema) = orders.changed(&json!({ "sample": 10 })).await?;
    for table in ["orders", "daily"] {
        let mut world = orders.twin.world();
        world.rows.insert(format!("{schema}.{table}"), 1);
        world.rows.insert(format!("main.sales.{table}"), 10);
    }
    let diff = orders.diff(&copy).await?;
    assert_eq!(names(&diff).len(), 2);
    assert!(diff["sampled"]["percent"].is_number(), "{diff}");
    assert!(!diff.to_string().contains("\"rows\""), "{diff}");
    Ok(())
}

#[tokio::test]
async fn only_a_copy_that_the_caller_may_read_has_a_diff() -> Fallible {
    let orders = Orders::deployed().await?;
    let (copy, _) = orders.changed(&json!({})).await?;
    let source = get(
        &orders.app(orders.asha)?,
        &orders.at(&orders.source, "/diff"),
    )
    .await?;
    assert_eq!(source.status, StatusCode::CONFLICT, "{}", source.body);

    // Another organization, and a member without `read` who does not own the copy.
    let away = Workspace::make(&orders.db, "away").await?;
    let there = away.path(&format!("/{copy}/diff"));
    let other = app(
        &orders.db,
        away.person(),
        Setup {
            holds: READER,
            ..Setup::default()
        },
    )?;
    assert_eq!(get(&other, &there).await?.status, StatusCode::NOT_FOUND);
    let nobody = app(&orders.db, orders.place.person(), Setup::default())?;
    let hidden = get(&nobody, &orders.at(&copy, "/diff")).await?;
    assert_eq!(hidden.status, StatusCode::NOT_FOUND, "{}", hidden.body);
    Ok(())
}
