// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Pipelines that read the changes of a database: what a person confirms before a slot is made, dropped or left
//! standing, how each table's stream follows its runs, and how one is taken out or synced again.

use krishiv_platform_pipelines::slot_seams::{
    ChangeRead, HeldSlot, SlotEvent, SlotPermission, SlotReport, SlotStanding, SlotStart, Slots,
    SourceFacts, StreamError, StreamPhase, StreamReport, WantedSlot,
};
use krishiv_platform_pipelines::{
    CANNOT_REPLAY, CONFIRMATION_REQUIRED, SLOT_LOST, SLOT_ORPHANED, SOURCE_ALREADY_READ,
};
use krishiv_platform_types::{PipelineId, PlatformId as _, WorkspaceId};

use super::*;

const ORDERS: &str = "public.orders";
const ITEMS: &str = "public.items";
const SERVER: &str = "crm.example.com:5432";
const ELSEWHERE: &str = "other.example.com:5432";

/// A slot in the record, with what the real one keeps beside what a pipeline sees.
#[derive(Clone)]
struct Kept {
    pipeline: Uuid,
    slot: HeldSlot,
    made: bool,
}

/// The record of slots, in memory: it does not go back with a transaction.
#[derive(Clone, Default)]
struct Record(Arc<Mutex<Book>>);

#[derive(Default)]
struct Book {
    kept: Vec<Kept>,
    /// Who began each drop.
    drops: Vec<Uuid>,
    /// The tables each reservation asked for.
    reserved: Vec<Vec<String>>,
    reports: Vec<SlotReport>,
    reading: Option<bool>,
    /// How often the connection was looked at.
    looks: usize,
    /// After so many looks the connection is to another server.
    moves_after: Option<usize>,
}

impl Record {
    fn book(&self) -> MutexGuard<'_, Book> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn count(&self) -> usize {
        self.book().kept.len()
    }

    fn stands(&self, standing: SlotStanding) {
        for kept in &mut self.book().kept {
            kept.slot.standing = standing;
        }
    }

    /// A run had the permission to make the slots.
    fn begun(&self) {
        for kept in &mut self.book().kept {
            kept.slot.begun = true;
        }
    }

    /// The source has dropped the slots that were on their way out, and the record of them is gone.
    fn dropped(&self) {
        let stays = |kept: &Kept| kept.slot.standing != SlotStanding::Dropping;
        self.book().kept.retain(stays);
    }
}

fn refused(class: &str) -> ApiError {
    ApiError::new(ErrorCode::NotReady, "The record refuses.").with_class(class, None)
}

impl Slots for Record {
    fn facts<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        subject: &'a Subject,
        connection: Uuid,
    ) -> SeamFuture<'a, SourceFacts> {
        Box::pin(async move {
            let mut book = self.book();
            let moved = book.moves_after.is_some_and(|looks| book.looks >= looks);
            book.looks += 1;
            let other = book.kept.iter().find(|kept| {
                kept.slot.connection_id == connection && kept.pipeline != subject.pipeline_id
            });
            Ok(SourceFacts {
                server: if moved { ELSEWHERE } else { SERVER }.to_owned(),
                database: "crm".to_owned(),
                wal_limit_bytes: Some(1 << 30),
                read_by: other.map(|kept| kept.pipeline),
            })
        })
    }

    fn of_pipeline<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        subject: &'a Subject,
    ) -> SeamFuture<'a, Vec<HeldSlot>> {
        Box::pin(async move {
            let book = self.book();
            let ours = book.kept.iter();
            let ours = ours.filter(|kept| kept.pipeline == subject.pipeline_id);
            Ok(ours.map(|kept| kept.slot.clone()).collect())
        })
    }

    fn reserve<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        subject: &'a Subject,
        wanted: &'a WantedSlot,
        _by: Uuid,
    ) -> SeamFuture<'a, Uuid> {
        Box::pin(async move {
            let mut book = self.book();
            book.reserved.push(wanted.tables.clone());
            // As the real one does: the record of a slot that nothing made gives way to another publication.
            book.kept.retain(|kept| {
                kept.pipeline != subject.pipeline_id
                    || kept.slot.connection_id != wanted.connection_id
                    || kept.slot.begun
                    || kept.slot.standing != SlotStanding::Usable
                    || (kept.slot.managed == wanted.managed
                        && kept.slot.publication == wanted.publication)
            });
            let there = book.kept.iter().find(|kept| {
                kept.pipeline == subject.pipeline_id
                    && kept.slot.connection_id == wanted.connection_id
            });
            if let Some(kept) = there {
                return match kept.slot.standing {
                    SlotStanding::Usable | SlotStanding::Lost => Ok(kept.slot.id),
                    SlotStanding::Dropping | SlotStanding::Orphaned => Err(refused(SLOT_ORPHANED)),
                };
            }
            let id = Uuid::now_v7();
            book.kept.push(Kept {
                pipeline: subject.pipeline_id,
                slot: HeldSlot {
                    id,
                    connection_id: wanted.connection_id,
                    slot_name: wanted.slot_name.clone(),
                    publication: wanted.publication.clone(),
                    managed: wanted.managed,
                    server: wanted.server.clone(),
                    database: wanted.database.clone(),
                    standing: SlotStanding::Usable,
                    begun: false,
                    retained_wal_bytes: Some(4096),
                    safe_wal_size: Some(1 << 20),
                    wal_rate: Some(1024),
                },
                made: false,
            });
            Ok(id)
        })
    }

    fn begin_drop<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        id: Uuid,
        by: Uuid,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let mut book = self.book();
            let Some(kept) = book.kept.iter_mut().find(|kept| kept.slot.id == id) else {
                return Err(ApiError::not_found());
            };
            if kept.slot.standing == SlotStanding::Usable && !kept.slot.begun {
                book.kept.retain(|kept| kept.slot.id != id);
                return Ok(());
            }
            if kept.slot.standing != SlotStanding::Dropping {
                kept.slot.standing = SlotStanding::Dropping;
                book.drops.push(by);
            }
            Ok(())
        })
    }

    fn starting<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        id: Uuid,
    ) -> SeamFuture<'a, SlotPermission> {
        Box::pin(async move {
            let mut book = self.book();
            let Some(kept) = book.kept.iter_mut().find(|kept| kept.slot.id == id) else {
                return Err(ApiError::not_found());
            };
            let begun = std::mem::replace(&mut kept.slot.begun, true);
            Ok(match (kept.made, begun) {
                (true, _) => SlotPermission::Existing,
                (false, true) => SlotPermission::ResumeCreation,
                (false, false) => SlotPermission::CreateConfirmed,
            })
        })
    }

    fn reported<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        report: &'a SlotReport,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            let mut book = self.book();
            book.reports.push(report.clone());
            let kept = book
                .kept
                .iter_mut()
                .find(|kept| kept.slot.id == report.slot_id);
            if let (Some(kept), SlotEvent::Made { .. }) = (kept, &report.event) {
                kept.made = true;
            }
            Ok(())
        })
    }

    fn reading<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _subject: &'a Subject,
        running: bool,
    ) -> SeamFuture<'a, ()> {
        Box::pin(async move {
            self.book().reading = Some(running);
            Ok(())
        })
    }
}

fn read(connection: &str, object: &str) -> ChangeRead {
    ChangeRead {
        connection: connection.to_owned(),
        object: object.to_owned(),
        mode: "snapshot_then_changes".to_owned(),
        publication: None,
    }
}

/// `orders`, which takes in these tables.
fn reader(changes: Vec<ChangeRead>) -> Member {
    let mut names: Vec<String> = changes.iter().map(|read| read.connection.clone()).collect();
    names.dedup();
    Member {
        reads: names.clone(),
        connections: names,
        changes,
        ..member("orders", DatasetClass::Added)
    }
}

/// A pipeline that reads changes, and the record of its slots.
struct Cdc {
    it: Running,
    record: Record,
    connection: Uuid,
}

impl Cdc {
    /// The files read these tables, and nothing is deployed.
    async fn planned(changes: Vec<ChangeRead>) -> Fallible<Self> {
        let record = Record::default();
        let mut fake = deployed::Fake::new();
        fake.slots = Some(Arc::new(record.clone()));
        let connection = Uuid::now_v7();
        {
            let mut world = fake.world();
            world.connections.insert("crm".to_owned(), connection);
            world.connections.insert("erp".to_owned(), Uuid::now_v7());
            world.members = vec![reader(changes)];
        }
        Ok(Self {
            it: Running::over(Case::with(fake).await?)?,
            record,
            connection,
        })
    }

    /// Two tables of one source, deployed with a yes to the slot.
    async fn deployed() -> Fallible<Self> {
        let cdc = Self::planned(vec![read("crm", ORDERS), read("crm", ITEMS)]).await?;
        cdc.deploy_confirmed().await?;
        Ok(cdc)
    }

    /// Deployed, with a run in which the engine made the slot and both tables stream.
    async fn streaming() -> Fallible<(Self, Uuid)> {
        let cdc = Self::deployed().await?;
        let job_run = cdc.it.started().await?;
        cdc.all_stream(0).await?;
        cdc.it.step(job_run).await?;
        assert_eq!(
            cdc.states().await?,
            ["public.items streaming", "public.orders streaming"]
        );
        Ok((cdc, job_run))
    }

    /// The files read something else from now on.
    fn files(&self, changes: Vec<ChangeRead>) {
        let mut world = self.it.case.fake.world();
        world.fingerprint.push('+');
        world.members = vec![if changes.is_empty() {
            member("orders", DatasetClass::Unchanged)
        } else {
            Member {
                class: DatasetClass::Unchanged,
                ..reader(changes)
            }
        }];
    }

    async fn plan(&self) -> Fallible<Answer> {
        send(&self.it.owner, "POST", &self.it.case.at(":validate"), None).await
    }

    /// The body of a deploy that says yes to everything that the plan does to a slot.
    async fn yes(&self) -> Fallible<Value> {
        let plan = self.plan().await?;
        assert_eq!(plan.status, StatusCode::OK, "{}", plan.body);
        let slots = plan.body["slots"]
            .as_array()
            .ok_or("no slots in the plan")?;
        let yes: Vec<Value> = slots
            .iter()
            .map(|slot| {
                json!({
                    "action": slot["action"], "connection_id": slot["connection_id"],
                    "slot_name": slot["slot_name"], "publication": slot["publication"],
                    "server": slot["server"], "database": slot["database"],
                })
            })
            .collect();
        Ok(json!({ "fingerprint": plan.text("fingerprint")?, "slot_confirmations": yes }))
    }

    async fn deploy_confirmed(&self) -> Fallible {
        let answer = self.it.case.deploy(&self.yes().await?).await?;
        assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
        assert_eq!(answer.text("state")?, "live");
        Ok(())
    }

    fn slot_name(&self) -> Fallible<String> {
        let id = self.it.case.id.parse::<PipelineId>()?.to_string();
        let plain = id.rsplit('_').next().ok_or("no id")?;
        Ok(format!("krishiv_{plain}"))
    }

    /// The path of something in the workspace.
    fn at(&self, rest: &str) -> String {
        let ws = WorkspaceId::from_uuid(self.it.case.place.ws);
        format!("/api/v1/w/{ws}{rest}")
    }

    async fn get(&self, rest: &str) -> Fallible<Answer> {
        send(&self.it.owner, "GET", &self.at(rest), None).await
    }

    async fn post(&self, rest: &str, body: &Value) -> Fallible<Answer> {
        send(&self.it.owner, "POST", &self.at(rest), Some(body)).await
    }

    /// Each stream with its state and the class of its error.
    async fn states(&self) -> Fallible<Vec<String>> {
        self.it
            .texts(
                "SELECT concat_ws(' ', source_object, state, last_error_class) FROM ingest_streams \
                 ORDER BY source_object, created_at, id",
            )
            .await
    }

    /// The live stream of `object`, as the API shows it.
    async fn stream(&self, object: &str) -> Fallible<Value> {
        let page = self.get("/ingest/streams").await?;
        assert_eq!(page.status, StatusCode::OK, "{}", page.body);
        let items = page.body["items"].as_array().ok_or("no items")?;
        let found = items.iter().find(|item| item["source_object"] == object);
        Ok(found.ok_or("no such stream")?.clone())
    }

    async fn id_of(&self, object: &str) -> Fallible<String> {
        let stream = self.stream(object).await?;
        Ok(stream["id"].as_str().ok_or("no id")?.to_owned())
    }

    /// What the run of the ask number `nth` was told about slots.
    fn told(&self, nth: usize) -> Fallible<Vec<SlotStart>> {
        let shop = self.it.work.shop();
        Ok(shop.asks.get(nth).ok_or("no such ask")?.slots.clone())
    }

    fn told_one(&self, nth: usize) -> Fallible<SlotStart> {
        self.told(nth)?
            .pop()
            .ok_or_else(|| "told of no slot".into())
    }

    /// The engine's run `nth` reports these streams from now on.
    fn reports(&self, nth: usize, streams: Vec<StreamReport>) -> Fallible {
        let mut shop = self.it.work.shop();
        let request = shop.asks.get(nth).ok_or("no such ask")?.request_id;
        let run = shop.runs.get_mut(&request).ok_or("no such run")?;
        "RUNNING".clone_into(&mut run.status);
        run.streams = streams;
        Ok(())
    }

    /// The engine's run `nth` has made the slot, and every stream that it was given streams.
    async fn all_stream(&self, nth: usize) -> Fallible {
        let start = self.told_one(nth)?;
        let streams = start.streams.iter();
        self.reports(
            nth,
            streams
                .map(|stream| phase(stream.stream_id, StreamPhase::Streaming))
                .collect(),
        )?;
        let mut shop = self.it.work.shop();
        let request = shop.asks.get(nth).ok_or("no such ask")?.request_id;
        let run = shop.runs.get_mut(&request).ok_or("no such run")?;
        run.slots = vec![SlotReport {
            slot_id: start.slot_id,
            event: SlotEvent::Made {
                system_identifier: "71".to_owned(),
                resumed: false,
            },
        }];
        Ok(())
    }

    /// The engine's run `nth` ends well.
    async fn ends(&self, nth: usize, job_run: Uuid) -> Fallible {
        self.it.work.says(nth, "SUCCEEDED", vec![committed()])?;
        assert_eq!(self.it.step(job_run).await?, COMPLETED);
        Ok(())
    }

    /// Asks for `object` to be synced again, and gives the id of the request.
    async fn asked_resync(&self, object: &str) -> Fallible<String> {
        let id = self.id_of(object).await?;
        let asked = self
            .post(
                &format!("/ingest/streams/{id}:resync"),
                &json!({ "reason": "a key changed" }),
            )
            .await?;
        assert_eq!(asked.status, StatusCode::CREATED, "{}", asked.body);
        assert_eq!(asked.text("state")?, "estimated");
        asked.text("id")
    }

    async fn confirm(&self, request: &str) -> Fallible<Answer> {
        self.post(
            &format!("/resync-requests/{request}:confirm"),
            &json!({ "table_name": "orders" }),
        )
        .await
    }

    async fn confirmed_resync(&self, object: &str) -> Fallible<String> {
        let request = self.asked_resync(object).await?;
        let yes = self.confirm(&request).await?;
        assert_eq!(yes.status, StatusCode::ACCEPTED, "{}", yes.body);
        assert_eq!(yes.text("state")?, "confirmed");
        Ok(request)
    }

    async fn request(&self, request: &str) -> Fallible<Value> {
        let shown = self.get(&format!("/resync-requests/{request}")).await?;
        assert_eq!(shown.status, StatusCode::OK, "{}", shown.body);
        Ok(shown.body)
    }

    async fn delete(&self, query: &str) -> Fallible<Answer> {
        send(&self.it.owner, "DELETE", &self.it.case.at(query), None).await
    }
}

fn phase(stream_id: Uuid, phase: StreamPhase) -> StreamReport {
    StreamReport {
        stream_id,
        phase: Some(phase),
        ..StreamReport::default()
    }
}

fn facts<'a>(answer: &'a Answer, name: &str) -> &'a Value {
    &answer.body["error"]["details"][name]
}

#[tokio::test]
async fn a_slot_is_made_only_after_a_yes_to_the_very_slot_of_the_plan() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS), read("crm", ITEMS)]).await?;
    let name = cdc.slot_name()?;
    let plan = cdc.plan().await?;
    let slot = &plan.body["slots"][0];
    assert_eq!(slot["action"], "create", "{}", plan.body);
    assert_eq!(slot["slot_name"], name);
    assert_eq!(slot["publication"], name);
    assert_eq!(slot["publication_mode"], "managed");
    assert_eq!(slot["server"], SERVER);
    assert_eq!(slot["tables"], json!([ITEMS, ORDERS]));
    assert_eq!(slot["wal_limit_bytes"], 1 << 30);

    let without = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(without.status, StatusCode::CONFLICT, "{}", without.body);
    assert_eq!(without.class(), CONFIRMATION_REQUIRED);
    assert_eq!(facts(&without, "slots")[0]["slot_name"], name);

    let yes = cdc.yes().await?;
    let mut blind = yes.clone();
    blind["fingerprint"] = Value::Null;
    let answer = cdc.it.case.deploy(&blind).await?;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    for (field, other) in [
        ("slot_name", json!("krishiv_other")),
        ("publication", json!("other")),
        ("action", json!("drop")),
        ("server", json!(ELSEWHERE)),
        ("database", json!("other")),
    ] {
        let mut wrong = yes.clone();
        wrong["slot_confirmations"][0][field] = other;
        let answer = cdc.it.case.deploy(&wrong).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    }
    assert_eq!(cdc.it.case.fake.asked(), 0);
    assert_eq!(cdc.record.count(), 0, "nothing was recorded");
    assert!(cdc.states().await?.is_empty());

    cdc.deploy_confirmed().await?;
    assert_eq!(cdc.record.count(), 1);
    assert_eq!(
        cdc.states().await?,
        ["public.items pending", "public.orders pending"]
    );
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_reads_the_source_no_more_drops_the_slot_after_a_yes() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.record.begun();
    cdc.files(Vec::new());
    let plan = cdc.plan().await?;
    assert_eq!(plan.body["slots"][0]["action"], "drop", "{}", plan.body);
    let without = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(without.class(), CONFIRMATION_REQUIRED, "{}", without.body);
    assert!(cdc.record.book().drops.is_empty());

    cdc.deploy_confirmed().await?;
    assert_eq!(
        cdc.record.book().drops,
        [cdc.it.case.maker.principal_id],
        "by the person who said yes"
    );
    assert_eq!(
        cdc.states().await?,
        ["public.items removed", "public.orders removed"]
    );
    let waiting = cdc
        .it
        .texts("SELECT source_object FROM ingest_streams WHERE detached_at IS NULL OR unpublished_at IS NULL")
        .await?;
    assert!(waiting.is_empty(), "the whole slot goes: {waiting:?}");
    Ok(())
}

#[tokio::test]
async fn another_table_of_the_source_needs_no_confirmation() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.record.begun();
    cdc.files(vec![read("crm", ORDERS), read("crm", "public.refunds")]);
    cdc.it.case.deployed().await?;
    assert_eq!(cdc.record.count(), 1);
    assert_eq!(
        cdc.record.book().reserved.last(),
        Some(&vec![ORDERS.to_owned(), "public.refunds".to_owned()])
    );
    assert_eq!(
        cdc.states().await?,
        [
            "public.items removed",
            "public.orders pending",
            "public.refunds pending"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_source_has_one_reader() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS)]).await?;
    let other = Uuid::now_v7();
    cdc.record.book().kept.push(Kept {
        pipeline: other,
        slot: HeldSlot {
            id: Uuid::now_v7(),
            connection_id: cdc.connection,
            slot_name: "krishiv_other".to_owned(),
            publication: "krishiv_other".to_owned(),
            managed: true,
            server: SERVER.to_owned(),
            database: "crm".to_owned(),
            standing: SlotStanding::Usable,
            begun: true,
            retained_wal_bytes: None,
            safe_wal_size: None,
            wal_rate: None,
        },
        made: true,
    });
    let answer = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(answer.class(), SOURCE_ALREADY_READ, "{}", answer.body);
    let other = PipelineId::from_uuid(other).to_string();
    assert_eq!(facts(&answer, "pipeline_id"), &json!(other));
    assert!(answer.message().contains(&other));
    Ok(())
}

#[tokio::test]
async fn the_publication_of_a_slot_does_not_change_under_it() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.record.begun();
    cdc.files(vec![ChangeRead {
        publication: Some("theirs".to_owned()),
        ..read("crm", ORDERS)
    }]);
    let answer = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
    assert_eq!(answer.class(), "KRISHIV_PIPELINE_FLOW_UNSUPPORTED");
    Ok(())
}

#[tokio::test]
async fn a_slot_on_its_way_out_is_in_the_way_of_a_deploy() -> Fallible {
    let cdc = Cdc::deployed().await?;
    for standing in [SlotStanding::Dropping, SlotStanding::Orphaned] {
        cdc.record.stands(standing);
        cdc.files(vec![read("crm", ORDERS)]);
        let answer = cdc.it.case.deploy(&json!({})).await?;
        assert_eq!(answer.status, StatusCode::CONFLICT, "{}", answer.body);
        assert_eq!(answer.class(), SLOT_ORPHANED);
        assert_eq!(facts(&answer, "slot_name"), &json!(cdc.slot_name()?));
    }
    Ok(())
}

#[tokio::test]
async fn a_pause_says_what_it_risks_and_shows_in_the_streams() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let bare = cdc.it.call(":pause").await?;
    assert_eq!(bare.status, StatusCode::CONFLICT, "{}", bare.body);
    assert_eq!(bare.class(), CONFIRMATION_REQUIRED);
    let slot = &facts(&bare, "slots")[0];
    assert_eq!(slot["retained_wal_bytes"], 4096);
    assert!(slot["loss_expected_at"].is_string(), "{slot}");

    let path = cdc.it.case.at(":pause");
    let wrong = json!({ "confirm_slot": "krishiv_other" });
    let wrong = send(&cdc.it.owner, "POST", &path, Some(&wrong)).await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    let right = json!({ "confirm_slot": cdc.slot_name()? });
    let right = send(&cdc.it.owner, "POST", &path, Some(&right)).await?;
    assert_eq!(right.status, StatusCode::OK, "{}", right.body);
    assert_eq!(
        cdc.states().await?,
        ["public.items paused", "public.orders paused"]
    );
    assert!(cdc.record.book().drops.is_empty(), "a pause keeps the slot");

    let on = cdc.it.call(":resume").await?;
    assert_eq!(on.status, StatusCode::OK, "{}", on.body);
    assert_eq!(
        cdc.states().await?,
        ["public.items pending", "public.orders pending"]
    );
    Ok(())
}

#[tokio::test]
async fn a_deleted_pipeline_drops_its_slot_and_comes_back_with_streams_to_sync() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.record.begun();
    let name = cdc.slot_name()?;
    let bare = cdc.delete("").await?;
    assert_eq!(bare.class(), CONFIRMATION_REQUIRED, "{}", bare.body);
    let wrong = cdc.delete("?confirm_slot=krishiv_other").await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    assert!(cdc.record.book().drops.is_empty());

    let gone = cdc.delete(&format!("?confirm_slot={name}")).await?;
    assert_eq!(gone.status, StatusCode::NO_CONTENT, "{}", gone.body);
    assert_eq!(cdc.record.book().drops.len(), 1);
    assert_eq!(
        cdc.states().await?,
        ["public.items removed", "public.orders removed"]
    );
    cdc.record.dropped();

    let back = cdc.it.call(":undelete").await?;
    assert_eq!(back.status, StatusCode::OK, "{}", back.body);
    let live = cdc
        .it
        .texts(
            "SELECT concat_ws(' ', source_object, state, last_error_class) FROM ingest_streams \
             WHERE state <> 'removed' ORDER BY source_object",
        )
        .await?;
    assert_eq!(
        live,
        [
            format!("public.items failed {SLOT_LOST}"),
            format!("public.orders failed {SLOT_LOST}")
        ],
        "changes are missing, so nothing goes on by itself"
    );
    // A run does not make a slot that nobody confirmed.
    cdc.it.started().await?;
    assert!(cdc.told(0)?.is_empty());
    assert_eq!(cdc.record.count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_start_gives_the_permission_to_make_the_slot_once() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let job_run = cdc.it.queued().await?;
    cdc.it.step(job_run).await?;
    cdc.it.work.shop().not_yet = true;
    cdc.it.step(job_run).await?;
    let first = cdc.told_one(0)?;
    assert_eq!(first.permission, SlotPermission::CreateConfirmed);
    assert_eq!(first.slot_name, cdc.slot_name()?);
    assert!(first.managed);
    let objects: Vec<&str> = first.streams.iter().map(|s| s.object.as_str()).collect();
    assert_eq!(objects, [ITEMS, ORDERS]);
    assert!(first.leave.is_empty());

    // The same start again: the engine may have made a part of it.
    cdc.it.work.shop().not_yet = false;
    asks::an_hour_later(&cdc.it).await?;
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running, "resolved");
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running, "started");
    let second = cdc.told_one(1)?;
    assert_eq!(second.permission, SlotPermission::ResumeCreation);
    assert_eq!(
        (second.slot_id, &second.streams),
        (first.slot_id, &first.streams)
    );

    cdc.all_stream(1).await?;
    cdc.it.step(job_run).await?;
    assert_eq!(cdc.record.book().reading, Some(true));
    cdc.ends(1, job_run).await?;
    assert_eq!(cdc.record.book().reading, Some(false));
    cdc.it.started().await?;
    assert_eq!(cdc.told_one(2)?.permission, SlotPermission::Existing);
    Ok(())
}

#[tokio::test]
async fn a_stream_follows_its_run_and_a_repeated_report_writes_nothing() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let job_run = cdc.it.started().await?;
    let start = cdc.told_one(0)?;
    let (items, orders) = (start.streams[0].stream_id, start.streams[1].stream_id);
    let copying = StreamReport {
        rows_copied: Some(10),
        rows_total: Some(40),
        ..phase(orders, StreamPhase::Snapshotting)
    };
    cdc.reports(0, vec![copying])?;
    cdc.it.step(job_run).await?;
    let shown = cdc.stream(ORDERS).await?;
    assert_eq!(shown["state"], "snapshotting");
    assert_eq!(
        (&shown["rows_copied"], &shown["rows_total"]),
        (&json!(10), &json!(40))
    );

    let failed = StreamReport {
        error: Some(StreamError {
            class: "KRISHIV_INGEST_KEY_MISSING".to_owned(),
            sqlstate: Some("42704".to_owned()),
            constraint: None,
            table: Some(ITEMS.to_owned()),
        }),
        ..phase(items, StreamPhase::Failed)
    };
    let streaming = StreamReport {
        position: Some("0/16B3748".to_owned()),
        committed_us: Some(1_798_000_000_000_000),
        lag_seconds: Some(2),
        lag_bytes: Some(512),
        ..phase(orders, StreamPhase::Streaming)
    };
    // A stream that is not of this pipeline is left out.
    let foreign = phase(Uuid::now_v7(), StreamPhase::Failed);
    cdc.reports(0, vec![foreign, failed, streaming])?;
    cdc.it.step(job_run).await?;
    let orders = cdc.stream(ORDERS).await?;
    assert_eq!(
        orders["state"], "streaming",
        "the other one did not stop it"
    );
    assert_eq!(orders["position"], "0/16B3748");
    assert_eq!(orders["lag_seconds"], 2);
    assert_eq!(orders["rows_copied"], 10, "what is not reported stays");
    assert!(orders["last_commit_at"].is_string());
    let items = cdc.stream(ITEMS).await?;
    assert_eq!(items["state"], "failed");
    assert_eq!(
        items["last_error"],
        json!({
            "class": "KRISHIV_INGEST_KEY_MISSING", "sqlstate": "42704", "constraint": null, "table": ITEMS,
        })
    );

    let written = "SELECT concat_ws(' ', s.source_object, s.version, s.last_seq, s.updated_at) FROM ingest_streams s \
                   UNION ALL SELECT concat('told ', count(*)) FROM outbox WHERE type = 'stream.state' ORDER BY 1";
    let before = cdc.it.texts(written).await?;
    cdc.it.step(job_run).await?;
    cdc.it.step(job_run).await?;
    assert_eq!(cdc.it.texts(written).await?, before);

    let id = cdc.id_of(ORDERS).await?;
    let events = cdc.get(&format!("/ingest/streams/{id}/events")).await?;
    let events = events.body["items"].as_array().ok_or("no events")?.clone();
    let mut steps: Vec<(i64, String)> = events
        .iter()
        .map(|e| {
            let after = e["after"].as_str().unwrap_or_default().to_owned();
            (e["seq"].as_i64().unwrap_or_default(), after)
        })
        .collect();
    steps.sort();
    let words: Vec<&str> = steps.iter().map(|(_, after)| after.as_str()).collect();
    assert_eq!(words, ["pending", "snapshotting", "streaming"]);
    Ok(())
}

#[tokio::test]
async fn events_of_streams_stay_for_thirty_days_and_their_numbers_go_on() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let trimmed = async || {
        let removed = cdc.it.pipelines.trim_stream_events().await;
        removed.map_err(|e| e.message().to_owned())
    };
    let count = "SELECT count(*)::text FROM ingest_events";
    assert_eq!(trimmed().await?, 0);
    assert_eq!(cdc.it.texts(count).await?, ["2"], "one for each stream");
    cdc.it
        .sql(
            "UPDATE ingest_events SET at = now() - CASE (SELECT source_object FROM ingest_streams s \
             WHERE s.id = stream_id) WHEN 'public.orders' THEN interval '31 days' ELSE interval '29 days' END",
        )
        .await?;
    assert_eq!(trimmed().await?, 1);
    assert_eq!(cdc.it.texts(count).await?, ["1"]);

    let job_run = cdc.it.started().await?;
    let start = cdc.told_one(0)?;
    cdc.reports(
        0,
        vec![phase(start.streams[1].stream_id, StreamPhase::Streaming)],
    )?;
    cdc.it.step(job_run).await?;
    let newest = "SELECT e.seq::text FROM ingest_events e JOIN ingest_streams s ON s.id = e.stream_id \
                  WHERE s.source_object = 'public.orders' ORDER BY e.seq";
    assert_eq!(cdc.it.texts(newest).await?, ["2"]);
    Ok(())
}

#[tokio::test]
async fn streams_are_shown_to_those_who_may_see_their_target_and_changed_by_managers() -> Fallible {
    let (cdc, _) = Cdc::streaming().await?;
    let id = cdc.id_of(ORDERS).await?;
    let one = cdc.at(&format!("/ingest/streams/{id}"));
    let list = cdc.at("/ingest/streams");
    let detach = json!({ "source_object": ORDERS, "reason": "not ours" });
    let resync = json!({ "reason": "x" });

    let nobody = cdc.it.other(&[])?;
    let reader = cdc.it.other(&["read"])?;
    let writer = cdc.it.other(&["read", "write"])?;
    assert_eq!(send(&nobody, "GET", &one, None).await?.status, 404);
    let page = send(&nobody, "GET", &list, None).await?;
    assert_eq!(page.body["items"], json!([]));
    assert_eq!(send(&reader, "GET", &one, None).await?.status, 200);
    for (who, status) in [(&nobody, 404), (&reader, 403), (&writer, 403)] {
        let answer = send(who, "POST", &format!("{one}:detach"), Some(&detach)).await?;
        assert_eq!(answer.status, status, "{}", answer.body);
        let answer = send(who, "POST", &format!("{one}:resync"), Some(&resync)).await?;
        assert_eq!(answer.status, status, "{}", answer.body);
    }

    cdc.it.case.fake.world().hidden = vec!["orders".to_owned()];
    assert_eq!(send(&reader, "GET", &one, None).await?.status, 404);
    let page = send(&reader, "GET", &list, None).await?;
    assert_eq!(page.body["items"], json!([]), "{}", page.body);

    // Nobody in another workspace meets it, whatever they hold there.
    let place = Workspace::beside(&cdc.it.case.db, cdc.it.case.place.org, "w2").await?;
    let ws = WorkspaceId::from_uuid(place.ws);
    let there = format!("/api/v1/w/{ws}/ingest/streams/{id}");
    let answer = send(&cdc.it.owner, "GET", &there, None).await?;
    assert_eq!(answer.status, 404, "{}", answer.body);
    assert_eq!(
        cdc.states().await?,
        ["public.items streaming", "public.orders streaming"]
    );
    Ok(())
}

#[tokio::test]
async fn a_detached_table_leaves_alone_and_its_end_waits_for_both_reports() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    let id = cdc.id_of(ORDERS).await?;
    let path = format!("/ingest/streams/{id}:detach");
    let wrong = json!({ "source_object": ITEMS, "reason": "x" });
    let wrong = cdc.post(&path, &wrong).await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);

    let body = json!({ "source_object": ORDERS, "reason": "moved" });
    let done = cdc.post(&path, &body).await?;
    assert_eq!(done.status, StatusCode::ACCEPTED, "{}", done.body);
    assert_eq!(done.text("state")?, "removed");
    let again = cdc.post(&path, &body).await?;
    assert_eq!(again.status, StatusCode::ACCEPTED, "{}", again.body);
    let events = "SELECT count(*)::text FROM ingest_events WHERE after = 'removed'";
    assert_eq!(cdc.it.texts(events).await?, ["1"], "a repeat does nothing");
    assert_eq!(cdc.record.count(), 1);
    assert!(cdc.record.book().drops.is_empty());
    let page = cdc.get("/ingest/streams").await?;
    assert_eq!(page.body["items"].as_array().map(Vec::len), Some(1));
    let page = cdc.get("/ingest/streams?state=removed").await?;
    assert_eq!(page.body["items"].as_array().map(Vec::len), Some(1));

    // The run under way still reports it, which revives nothing.
    cdc.it.step(job_run).await?;
    assert_eq!(
        cdc.states().await?,
        ["public.items streaming", "public.orders removed"]
    );
    cdc.ends(0, job_run).await?;

    // Each start names it until both steps are reported, also after a stop between the two.
    let job_run = cdc.it.started().await?;
    let start = cdc.told_one(1)?;
    assert_eq!((start.streams.len(), start.leave.len()), (1, 1));
    let left = start.leave[0].stream_id;
    let detached = StreamReport {
        stream_id: left,
        detached: true,
        ..StreamReport::default()
    };
    cdc.reports(1, vec![detached])?;
    cdc.it.step(job_run).await?;
    cdc.ends(1, job_run).await?;
    let job_run = cdc.it.started().await?;
    assert_eq!(cdc.told_one(2)?.leave.len(), 1, "not yet unpublished");
    let unpublished = StreamReport {
        stream_id: left,
        detached: true,
        unpublished: true,
        ..StreamReport::default()
    };
    cdc.reports(2, vec![unpublished])?;
    cdc.it.step(job_run).await?;
    cdc.it.step(job_run).await?;
    let kinds =
        "SELECT kind FROM ingest_events WHERE kind IN ('detached', 'unpublished') ORDER BY seq";
    assert_eq!(cdc.it.texts(kinds).await?, ["detached", "unpublished"]);
    cdc.ends(2, job_run).await?;
    cdc.it.started().await?;
    assert!(cdc.told_one(3)?.leave.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_deploy_adds_a_detached_table_again_only_after_the_files_left_it_out() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.record.begun();
    let id = cdc.id_of(ORDERS).await?;
    let body = json!({ "source_object": ORDERS, "reason": "moved" });
    let done = cdc
        .post(&format!("/ingest/streams/{id}:detach"), &body)
        .await?;
    assert_eq!(done.status, StatusCode::ACCEPTED, "{}", done.body);
    let both = || vec![read("crm", ORDERS), read("crm", ITEMS)];
    cdc.files(both());
    cdc.it.case.deployed().await?;
    assert_eq!(
        cdc.states().await?,
        ["public.items pending", "public.orders removed"]
    );
    cdc.files(vec![read("crm", ITEMS)]);
    cdc.it.case.deployed().await?;
    cdc.files(both());
    cdc.it.case.deployed().await?;
    assert_eq!(
        cdc.states().await?,
        [
            "public.items pending",
            "public.orders removed",
            "public.orders pending"
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_continuous_run_is_asked_to_stop_so_that_the_next_takes_the_change_up() -> Fallible {
    let (cdc, _) = Cdc::streaming().await?;
    assert_eq!(cdc.it.last("cancel").await?, "false");
    cdc.it.sql("UPDATE updates SET job_run_id = NULL").await?;
    cdc.confirmed_resync(ORDERS).await?;
    assert_eq!(cdc.it.last("cancel").await?, "true");
    Ok(())
}

#[tokio::test]
async fn a_sync_again_goes_over_several_starts_as_one_request() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    let request = cdc.asked_resync(ORDERS).await?;
    let shown = cdc.request(&request).await?;
    assert_eq!(shown["estimate"]["keeps_history"], false);
    assert_eq!(shown["warnings"].as_array().map(Vec::len), Some(2));
    assert_eq!(
        cdc.stream(ORDERS).await?["state"],
        "streaming",
        "only asked"
    );

    let wrong = json!({ "table_name": ORDERS });
    let path = format!("/resync-requests/{request}:confirm");
    let wrong = cdc.post(&path, &wrong).await?;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST, "{}", wrong.body);
    let yes = cdc.confirm(&request).await?;
    assert_eq!(yes.status, StatusCode::ACCEPTED, "{}", yes.body);
    assert_eq!(cdc.confirm(&request).await?.status, StatusCode::CONFLICT);
    let id = cdc.id_of(ORDERS).await?;
    let twice = cdc
        .post(
            &format!("/ingest/streams/{id}:resync"),
            &json!({ "reason": "again" }),
        )
        .await?;
    assert_eq!(twice.status, StatusCode::CONFLICT, "{}", twice.body);
    assert_eq!(cdc.stream(ORDERS).await?["pending_resync_id"], request);

    // The run that began before knows nothing of it.
    cdc.it.step(job_run).await?;
    assert_eq!(cdc.stream(ORDERS).await?["state"], "resync_pending");
    cdc.ends(0, job_run).await?;

    // The next one ends before the copy is done, and the one after it goes on with the same request.
    let job_run = cdc.it.started().await?;
    let first = cdc.told_one(1)?;
    let of = |start: &SlotStart| {
        let orders = start.streams.iter().find(|s| s.object == ORDERS);
        orders.and_then(|s| s.resync.clone())
    };
    let asked = of(&first).ok_or("the start has no sync")?;
    assert!(asked.tag.starts_with("krishiv_resync_"), "{}", asked.tag);
    assert!(
        first
            .streams
            .iter()
            .any(|s| s.object == ITEMS && s.resync.is_none()),
        "only the one table"
    );
    assert_eq!(cdc.stream(ORDERS).await?["state"], "resyncing");
    assert_eq!(cdc.request(&request).await?["state"], "running");
    cdc.ends(1, job_run).await?;
    let job_run = cdc.it.started().await?;
    let second = cdc.told_one(2)?;
    assert_eq!(of(&second), Some(asked.clone()));

    let orders = second.streams.iter().find(|s| s.object == ORDERS);
    let orders = orders.ok_or("no stream")?.stream_id;
    // Streaming alone does not end it, nor does the end of some other request.
    for resynced in [None, Some(Uuid::now_v7())] {
        let report = StreamReport {
            resynced,
            ..phase(orders, StreamPhase::Streaming)
        };
        cdc.reports(2, vec![report])?;
        cdc.it.step(job_run).await?;
        assert_eq!(cdc.stream(ORDERS).await?["state"], "resyncing");
    }
    let done = StreamReport {
        resynced: Some(asked.request_id),
        ..phase(orders, StreamPhase::Streaming)
    };
    cdc.reports(2, vec![done])?;
    cdc.it.step(job_run).await?;
    cdc.it.step(job_run).await?;
    assert_eq!(cdc.stream(ORDERS).await?["state"], "streaming");
    assert_eq!(cdc.request(&request).await?["state"], "done");
    cdc.ends(2, job_run).await?;
    cdc.it.started().await?;
    assert_eq!(of(&cdc.told_one(3)?), None);
    Ok(())
}

#[tokio::test]
async fn a_sync_that_fails_ends_its_request_and_can_be_asked_for_again() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    let request = cdc.confirmed_resync(ORDERS).await?;
    cdc.ends(0, job_run).await?;
    let job_run = cdc.it.started().await?;
    let start = cdc.told_one(1)?;
    let orders = start.streams.iter().find(|s| s.object == ORDERS);
    let orders = orders.ok_or("no stream")?.stream_id;
    cdc.reports(1, vec![phase(orders, StreamPhase::Failed)])?;
    cdc.it.step(job_run).await?;
    let stream = cdc.stream(ORDERS).await?;
    assert_eq!(stream["state"], "failed");
    assert_eq!(
        stream["last_error"]["class"],
        "KRISHIV_INGEST_STREAM_FAILED"
    );
    assert_eq!(stream["pending_resync_id"], Value::Null);
    let shown = cdc.request(&request).await?;
    assert_eq!(shown["state"], "failed");
    assert_eq!(shown["last_error_class"], "KRISHIV_INGEST_STREAM_FAILED");
    assert_ne!(cdc.confirmed_resync(ORDERS).await?, request);
    Ok(())
}

#[tokio::test]
async fn an_old_estimate_and_a_table_without_a_first_copy_are_not_synced() -> Fallible {
    let cdc = Cdc::planned(vec![
        read("crm", ORDERS),
        ChangeRead {
            mode: "changes".to_owned(),
            ..read("crm", ITEMS)
        },
    ])
    .await?;
    cdc.deploy_confirmed().await?;
    let id = cdc.id_of(ITEMS).await?;
    let body = json!({ "reason": "x" });
    let answer = cdc
        .post(&format!("/ingest/streams/{id}:resync"), &body)
        .await?;
    assert_eq!(answer.class(), CANNOT_REPLAY, "{}", answer.body);

    let request = cdc.asked_resync(ORDERS).await?;
    cdc.it
        .sql("UPDATE resync_requests SET expires_at = now() - interval '1 second', created_at = now() - interval '2 hours'")
        .await?;
    assert_eq!(cdc.request(&request).await?["state"], "expired");
    let late = cdc.confirm(&request).await?;
    assert_eq!(late.status, StatusCode::CONFLICT, "{}", late.body);
    assert_eq!(
        cdc.states().await?,
        ["public.items pending", "public.orders pending"]
    );
    cdc.confirmed_resync(ORDERS).await?;
    Ok(())
}

#[tokio::test]
async fn a_lost_slot_fails_its_streams_and_a_confirmed_sync_makes_it_again() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.ends(0, job_run).await?;
    cdc.record.stands(SlotStanding::Lost);

    let job_run = cdc.it.started().await?;
    assert!(cdc.told(1)?.is_empty(), "the run goes on without the slot");
    let lost = [
        format!("public.items failed {SLOT_LOST}"),
        format!("public.orders failed {SLOT_LOST}"),
    ];
    assert_eq!(cdc.states().await?, lost);
    cdc.ends(1, job_run).await?;
    assert!(cdc.record.book().drops.is_empty(), "nobody confirmed it");

    let request = cdc.asked_resync(ORDERS).await?;
    let shown = cdc.request(&request).await?;
    let warnings = &shown["warnings"];
    assert_eq!(warnings.as_array().map(Vec::len), Some(3), "{warnings}");
    assert_eq!(actions(&shown["slots"]), ["drop", "create"]);
    assert_eq!(shown["slots"][0]["slot_name"], cdc.slot_name()?);
    let yes = cdc.confirm(&request).await?;
    assert_eq!(yes.status, StatusCode::ACCEPTED, "{}", yes.body);
    assert_eq!(
        cdc.record.book().drops,
        [cdc.it.case.maker.principal_id],
        "by the person who confirmed"
    );

    // The old slot is still there: nothing starts, however often it is tried.
    let job_run = cdc.it.queued().await?;
    cdc.it.step(job_run).await?;
    for _ in 0..2 {
        assert_eq!(
            cdc.it.step(job_run).await?,
            Progress::Waiting("slot_dropping")
        );
    }
    assert_eq!(cdc.it.work.shop().asks.len(), 2);
    assert_eq!(cdc.record.book().drops.len(), 1);

    cdc.record.dropped();
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    let start = cdc.told_one(2)?;
    assert_eq!(start.permission, SlotPermission::CreateConfirmed);
    let objects: Vec<&str> = start.streams.iter().map(|s| s.object.as_str()).collect();
    assert_eq!(objects, [ORDERS], "the other one lacks changes");
    assert!(start.streams[0].resync.is_some());
    assert_eq!(
        cdc.states().await?,
        [lost[0].as_str(), "public.orders resyncing"]
    );

    // It is lost once more before the copy is done. The yes was to one drop, which was made.
    cdc.ends(2, job_run).await?;
    cdc.record.stands(SlotStanding::Lost);
    cdc.it.started().await?;
    assert!(cdc.told(3)?.is_empty());
    assert_eq!(cdc.record.book().drops.len(), 1, "no second drop");
    assert_eq!(cdc.states().await?, lost);
    let shown = cdc.request(&request).await?;
    assert_eq!(shown["state"], "failed");
    assert_eq!(shown["last_error_class"], SLOT_LOST);
    Ok(())
}

#[tokio::test]
async fn a_slot_that_no_run_made_is_confirmed_by_each_deploy() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.files(vec![read("crm", ORDERS)]);
    let plan = cdc.plan().await?;
    assert_eq!(actions(&plan.body["slots"]), ["create"], "{}", plan.body);
    let without = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(without.class(), CONFIRMATION_REQUIRED, "{}", without.body);

    // It may also have another publication, as nothing of it is on the source.
    cdc.files(vec![ChangeRead {
        publication: Some("theirs".to_owned()),
        ..read("crm", ORDERS)
    }]);
    cdc.deploy_confirmed().await?;
    assert_eq!(cdc.record.count(), 1);
    assert_eq!(cdc.record.book().kept[0].slot.publication, "theirs");
    assert!(cdc.record.book().drops.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_slot_made_anew_by_a_deploy_does_not_hide_the_changes_in_between() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.ends(0, job_run).await?;
    // The slot went, by hand for example, and no run has started since.
    cdc.record.stands(SlotStanding::Dropping);
    cdc.record.dropped();
    cdc.files(vec![
        read("crm", ORDERS),
        read("crm", ITEMS),
        read("crm", "public.refunds"),
    ]);
    cdc.deploy_confirmed().await?;

    cdc.it.started().await?;
    let start = cdc.told_one(1)?;
    assert_eq!(start.permission, SlotPermission::CreateConfirmed);
    let objects: Vec<&str> = start.streams.iter().map(|s| s.object.as_str()).collect();
    assert_eq!(objects, ["public.refunds"]);
    assert_eq!(
        cdc.states().await?,
        [
            format!("public.items failed {SLOT_LOST}"),
            format!("public.orders failed {SLOT_LOST}"),
            "public.refunds pending".to_owned()
        ]
    );
    Ok(())
}

#[tokio::test]
async fn the_record_of_a_failed_deploy_is_not_the_slot_of_the_live_version() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.ends(0, job_run).await?;
    {
        let mut book = cdc.record.book();
        let kept = book.kept.first_mut().ok_or("no slot")?;
        kept.slot.begun = false;
        kept.slot.managed = false;
        kept.slot.publication = "theirs".to_owned();
        kept.made = false;
    }
    let request = cdc.asked_resync(ORDERS).await?;
    let shown = cdc.request(&request).await?;
    assert_eq!(actions(&shown["slots"]), ["create"]);

    cdc.it.started().await?;
    assert!(cdc.told(1)?.is_empty(), "nobody confirmed a slot for it");
    cdc.confirm(&request).await?;
    Ok(())
}

#[tokio::test]
async fn a_slot_that_a_run_makes_while_a_deploy_leaves_it_goes_with_the_deploy() -> Fallible {
    let cdc = Cdc::deployed().await?;
    cdc.files(Vec::new());
    let plan = cdc.plan().await?;
    assert_eq!(actions(&plan.body["slots"]), ["drop"], "{}", plan.body);
    let without = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(without.class(), CONFIRMATION_REQUIRED, "{}", without.body);

    let yes = cdc.yes().await?;
    cdc.it.case.fake.world().reply = Reply::Lost;
    let answer = cdc.it.case.deploy(&yes).await?;
    assert!(answer.status.is_server_error(), "{}", answer.body);
    // A run of the version before made it, after the plan of this deploy.
    cdc.record.begun();
    assert_eq!(cdc.it.case.fake.sweep(&cdc.it.case.db).await?.finished, 1);
    let book = cdc.record.book();
    assert_eq!(book.drops, [cdc.it.case.maker.principal_id]);
    assert_eq!(book.kept[0].slot.standing, SlotStanding::Dropping);
    Ok(())
}

#[tokio::test]
async fn a_start_waits_for_a_deploy_and_is_then_of_the_new_version() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let job_run = cdc.it.queued().await?;
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    assert_eq!(cdc.it.last("state").await?, "resolving");

    cdc.files(vec![ChangeRead {
        publication: Some("theirs".to_owned()),
        ..read("crm", ORDERS)
    }]);
    let yes = cdc.yes().await?;
    cdc.it.case.fake.world().reply = Reply::Lost;
    let answer = cdc.it.case.deploy(&yes).await?;
    assert!(answer.status.is_server_error(), "{}", answer.body);
    assert_eq!(
        cdc.it.step(job_run).await?,
        Progress::Waiting("deploying"),
        "its slot is not that of the version before any more"
    );
    assert!(cdc.record.book().kept.iter().all(|kept| !kept.slot.begun));
    assert_eq!(
        cdc.states().await?,
        ["public.items pending", "public.orders pending"]
    );

    assert_eq!(cdc.it.case.fake.sweep(&cdc.it.case.db).await?.finished, 1);
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    assert_eq!(cdc.it.last("state").await?, "initializing");
    assert!(cdc.it.work.shop().asks.is_empty());
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    assert_eq!(cdc.it.last("state").await?, "running");
    let start = cdc.told_one(0)?;
    assert_eq!(start.publication, "theirs");
    assert_eq!(start.permission, SlotPermission::CreateConfirmed);
    let live = cdc
        .it
        .texts("SELECT engine_version::text FROM pipeline_versions WHERE state = 'live'")
        .await?;
    assert_eq!(live, [cdc.it.work.shop().asks[0].version.to_string()]);
    Ok(())
}

#[tokio::test]
async fn a_sync_says_that_the_next_run_makes_the_slot() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let request = cdc.confirmed_resync(ORDERS).await?;
    let shown = cdc.request(&request).await?;
    assert_eq!(actions(&shown["slots"]), ["create"], "{shown}");
    cdc.it.started().await?;
    assert_eq!(cdc.told_one(0)?.permission, SlotPermission::CreateConfirmed);
    Ok(())
}

#[tokio::test]
async fn a_yes_is_to_a_slot_on_one_server() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS)]).await?;
    let yes = cdc.yes().await?;
    let before = cdc.record.book().looks;
    let without = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(without.class(), CONFIRMATION_REQUIRED, "{}", without.body);
    let looks = cdc.record.book().looks;

    // The connection changes between the plan that the deploy makes and the record of the slot.
    cdc.record.book().moves_after = Some(looks + (looks - before));
    let late = cdc.it.case.deploy(&yes).await?;
    assert_eq!(late.status, StatusCode::CONFLICT, "{}", late.body);
    assert_eq!(cdc.record.count(), 0, "nothing was recorded");
    assert_eq!(
        cdc.it.case.states().await?,
        ["1 needs_decision", "2 pending"]
    );

    // It has changed before the deploy.
    let old = cdc.it.case.deploy(&yes).await?;
    assert_eq!(old.status, StatusCode::BAD_REQUEST, "{}", old.body);
    cdc.deploy_confirmed().await?;
    assert_eq!(cdc.record.book().kept[0].slot.server, ELSEWHERE);
    Ok(())
}

#[tokio::test]
async fn an_orphaned_slot_fails_its_streams_and_stands_in_the_way_of_a_sync() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let request = cdc.asked_resync(ORDERS).await?;
    cdc.record.stands(SlotStanding::Orphaned);
    let answer = cdc.confirm(&request).await?;
    assert_eq!(answer.class(), SLOT_ORPHANED, "{}", answer.body);
    let id = cdc.id_of(ORDERS).await?;
    let body = json!({ "reason": "x" });
    let asked = cdc
        .post(&format!("/ingest/streams/{id}:resync"), &body)
        .await?;
    assert_eq!(asked.class(), SLOT_ORPHANED, "{}", asked.body);
    cdc.it.started().await?;
    assert!(cdc.told(0)?.is_empty());
    assert_eq!(
        cdc.states().await?,
        [
            format!("public.items failed {SLOT_ORPHANED}"),
            format!("public.orders failed {SLOT_ORPHANED}")
        ]
    );
    Ok(())
}

/// What is done to the slots, in order.
fn actions(slots: &Value) -> Vec<&str> {
    let slots = slots.as_array().into_iter().flatten();
    slots.filter_map(|slot| slot["action"].as_str()).collect()
}

#[tokio::test]
async fn a_slot_that_is_lost_before_the_yes_needs_a_new_request() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.ends(0, job_run).await?;
    let request = cdc.asked_resync(ORDERS).await?;
    assert_eq!(cdc.request(&request).await?["slots"], json!([]));

    cdc.record.stands(SlotStanding::Lost);
    let answer = cdc.confirm(&request).await?;
    assert_eq!(answer.class(), CONFIRMATION_REQUIRED, "{}", answer.body);
    assert_eq!(actions(facts(&answer, "slots")), ["drop", "create"]);
    assert!(cdc.record.book().drops.is_empty(), "nobody was told of it");
    assert_eq!(cdc.request(&request).await?["state"], "estimated");

    cdc.confirmed_resync(ORDERS).await?;
    assert_eq!(cdc.record.book().drops.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_slot_that_is_lost_after_the_yes_is_not_dropped_by_it() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    let request = cdc.confirmed_resync(ORDERS).await?;
    cdc.ends(0, job_run).await?;
    cdc.record.stands(SlotStanding::Lost);

    cdc.it.started().await?;
    assert!(cdc.told(1)?.is_empty());
    assert!(cdc.record.book().drops.is_empty(), "nobody was told of it");
    assert_eq!(
        cdc.states().await?,
        [
            format!("public.items failed {SLOT_LOST}"),
            format!("public.orders failed {SLOT_LOST}")
        ]
    );
    let shown = cdc.request(&request).await?;
    assert_eq!(shown["state"], "failed");
    assert_eq!(shown["last_error_class"], SLOT_LOST);
    Ok(())
}

#[tokio::test]
async fn a_slot_that_is_gone_after_the_yes_is_not_made_again_by_it() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.confirmed_resync(ORDERS).await?;
    cdc.ends(0, job_run).await?;
    cdc.record.stands(SlotStanding::Dropping);
    cdc.record.dropped();
    let reserved = cdc.record.book().reserved.len();

    cdc.it.started().await?;
    assert!(cdc.told(1)?.is_empty());
    assert_eq!(cdc.record.book().reserved.len(), reserved);
    let orders = format!("public.orders failed {SLOT_LOST}");
    assert!(cdc.states().await?.contains(&orders));
    Ok(())
}

#[tokio::test]
async fn a_sync_makes_no_slot_on_a_server_that_was_not_told() -> Fallible {
    let (cdc, job_run) = Cdc::streaming().await?;
    cdc.ends(0, job_run).await?;
    cdc.record.stands(SlotStanding::Dropping);
    cdc.record.dropped();
    let request = cdc.asked_resync(ORDERS).await?;
    assert_eq!(cdc.request(&request).await?["slots"][0]["server"], SERVER);
    cdc.record.book().moves_after = Some(0);
    let answer = cdc.confirm(&request).await?;
    assert_eq!(answer.class(), CONFIRMATION_REQUIRED, "{}", answer.body);
    assert_eq!(facts(&answer, "slots")[0]["server"], ELSEWHERE);
    assert_eq!(cdc.request(&request).await?["state"], "estimated");
    Ok(())
}

#[tokio::test]
async fn a_start_that_waits_for_one_slot_gives_no_permission_for_another() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS), read("erp", "public.stock")]).await?;
    cdc.deploy_confirmed().await?;
    for kept in &mut cdc.record.book().kept {
        if kept.slot.connection_id == cdc.connection {
            kept.slot.standing = SlotStanding::Lost;
        }
    }
    cdc.confirmed_resync(ORDERS).await?;
    let job_run = cdc.it.queued().await?;
    cdc.it.step(job_run).await?;
    assert_eq!(
        cdc.it.step(job_run).await?,
        Progress::Waiting("slot_dropping")
    );
    let waits = |kept: &Kept| kept.slot.connection_id != cdc.connection && !kept.slot.begun;
    assert!(cdc.record.book().kept.iter().any(waits));

    cdc.record.dropped();
    assert_eq!(cdc.it.step(job_run).await?, Progress::Running);
    let told = cdc.told(0)?;
    assert_eq!(told.len(), 2);
    assert!(
        told.iter()
            .all(|start| start.permission == SlotPermission::CreateConfirmed)
    );
    Ok(())
}

#[tokio::test]
async fn a_source_whose_rights_changed_since_is_not_read_by_a_run_that_starts() -> Fallible {
    let cdc = Cdc::deployed().await?;
    let job_run = cdc.it.queued().await?;
    cdc.it.step(job_run).await?;
    cdc.it.case.fake.world().filtered_later = true;
    assert_ne!(cdc.it.step(job_run).await?, Progress::Running);
    assert!(cdc.it.work.shop().asks.is_empty(), "the engine hears of it");
    assert!(
        cdc.record.book().kept.iter().all(|kept| !kept.slot.begun),
        "the slot has no permission"
    );
    Ok(())
}

#[tokio::test]
async fn a_deploy_that_came_to_nothing_is_no_yes_for_the_next() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS)]).await?;
    let name = cdc.slot_name()?;
    let erp = cdc.it.case.fake.world().connections["erp"];
    for connection_id in [cdc.connection, erp] {
        cdc.record.book().kept.push(Kept {
            pipeline: cdc.it.case.id.parse::<PipelineId>()?.as_uuid(),
            slot: HeldSlot {
                id: Uuid::now_v7(),
                connection_id,
                slot_name: name.clone(),
                publication: name.clone(),
                managed: true,
                server: SERVER.to_owned(),
                database: "crm".to_owned(),
                standing: SlotStanding::Usable,
                begun: false,
                retained_wal_bytes: None,
                safe_wal_size: None,
                wal_rate: None,
            },
            made: false,
        });
    }
    let plan = cdc.plan().await?;
    assert_eq!(actions(&plan.body["slots"]), ["create"], "{}", plan.body);
    let refused = cdc.it.case.deploy(&json!({})).await?;
    assert_eq!(refused.class(), CONFIRMATION_REQUIRED, "{}", refused.body);
    cdc.deploy_confirmed().await?;
    let book = cdc.record.book();
    assert!(book.drops.is_empty(), "nothing of it is on the source");
    let left: Vec<Uuid> = book.kept.iter().map(|k| k.slot.connection_id).collect();
    assert_eq!(left, [cdc.connection]);
    Ok(())
}

#[tokio::test]
async fn the_trouble_of_one_source_does_not_stop_another() -> Fallible {
    let cdc = Cdc::planned(vec![read("crm", ORDERS), read("erp", "public.stock")]).await?;
    cdc.deploy_confirmed().await?;
    assert_eq!(cdc.record.count(), 2);
    for kept in &mut cdc.record.book().kept {
        if kept.slot.connection_id == cdc.connection {
            kept.slot.standing = SlotStanding::Lost;
        }
    }
    cdc.it.started().await?;
    let start = cdc.told_one(0)?;
    assert_eq!(start.connection, "erp");
    assert_eq!(
        cdc.states().await?,
        [
            format!("public.orders failed {SLOT_LOST}"),
            "public.stock pending".to_owned()
        ]
    );
    Ok(())
}
