// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Triggers that hear the outbox: a job that ended, a table that was updated and a file that arrived, with events
//! as their writers put them there.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::http::StatusCode;
use krishiv_platform_api::Caller;
use krishiv_platform_api::volumes::{VolumeFuture, VolumeReader, WatchedVolume};
use krishiv_platform_pipelines::Pipelines;
use krishiv_platform_pipelines::seams::{EventSource, SeamFuture, Watch};
use krishiv_platform_store::outbox::relay::{Pass, Relay};
use krishiv_platform_store::outbox::{NewEvent, append};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{PlatformId as _, VolumeId};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{Running, committed, setup};
use crate::common::{Fallible, app, pipelines};

const JOB: Uuid = Uuid::from_u128(0x0001);
const ORDERS: Uuid = Uuid::from_u128(0x000a);
const ITEMS: Uuid = Uuid::from_u128(0x000b);
const VOLUME: Uuid = Uuid::from_u128(0x0100);

/// One job, two tables and one volume, which everybody reads until `hidden` is set.
#[derive(Clone, Default)]
struct World {
    hidden: Arc<AtomicBool>,
}

impl World {
    fn seen(&self) -> bool {
        !self.hidden.load(Ordering::SeqCst)
    }
}

impl Watch for World {
    fn job<'a>(&'a self, _: &'a Caller, _: Uuid, name: &'a str) -> SeamFuture<'a, Option<Uuid>> {
        Box::pin(async move { Ok((self.seen() && name == "nightly").then_some(JOB)) })
    }

    fn table<'a>(&'a self, _: &'a Caller, _: Uuid, name: &'a str) -> SeamFuture<'a, Option<Uuid>> {
        Box::pin(async move {
            let id = match name {
                "main.sales.orders" => Some(ORDERS),
                "main.sales.items" => Some(ITEMS),
                _ => None,
            };
            Ok(id.filter(|_| self.seen()))
        })
    }

    fn may_read<'a>(&'a self, _: &'a Caller, _: Uuid, _: EventSource) -> SeamFuture<'a, bool> {
        Box::pin(async move { Ok(self.seen()) })
    }
}

impl VolumeReader for World {
    fn resolve<'a>(
        &'a self,
        _: &'a Caller,
        _: Uuid,
        _: &'a str,
    ) -> VolumeFuture<'a, Option<WatchedVolume>> {
        Box::pin(async move {
            Ok(self.seen().then(|| WatchedVolume {
                volume_id: VOLUME,
                prefix: "in".to_owned(),
            }))
        })
    }

    fn may_read<'a>(&'a self, _: &'a Caller, _: Uuid, _: Uuid) -> VolumeFuture<'a, bool> {
        Box::pin(async move { Ok(self.seen()) })
    }
}

/// A deployed pipeline with `triggers`, over a world it hears from.
async fn heard(triggers: Value) -> Fallible<(Running, World)> {
    let mut it = Running::new().await?;
    let world = World::default();
    let events = || {
        let mut setup = setup(&it.case, &it.work, &[]);
        let world = Arc::new(world.clone());
        setup.events = Some((world.clone(), world));
        setup
    };
    let owner = app(&it.case.db, it.case.maker, events())?;
    let over: Pipelines = pipelines(&it.case.db, &events());
    it.owner = owner;
    it.pipelines = over;
    it.triggered(triggers).await?;
    Ok((it, world))
}

impl Running {
    /// Puts an event on the outbox, as the writer of `kind` does, and relays it.
    async fn says_event(
        &self,
        kind: &str,
        subject: (&str, Uuid),
        seq: i64,
        data: Value,
    ) -> Fallible {
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        let event = NewEvent {
            id: Uuid::now_v7(),
            kind: kind.to_owned(),
            workspace_id: Some(place.ws),
            subject_type: subject.0.to_owned(),
            subject_id: subject.1,
            seq,
            actor: "{}".to_owned(),
            data: data.to_string(),
            schema: 1,
        };
        append(&mut tx, &event).await?;
        tx.commit().await?;
        // Readers see an event once the relay has given it its position.
        let store = self.case.db.store.clone();
        // One relay for the test: it holds the lease, so that another could not stamp until it ends.
        let mut relay = self.relay.lock().await;
        relay
            .get_or_insert_with(|| Relay::new(store, Arc::new(SystemClock), Uuid::now_v7()))
            .pass()
            .await?;
        Ok(())
    }

    /// A run of the job `job` ends in `state`.
    async fn job_ends(&self, job: Uuid, state: &str) -> Fallible {
        let run = Uuid::now_v7();
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        sqlx::query(
            "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
             run_as_principal) VALUES ($1, $2, $3, $4, 'nightly', $5, $6, 'manual', $5)",
        )
        .bind(place.org)
        .bind(place.ws)
        .bind(run)
        .bind(job)
        .bind(Uuid::now_v7())
        .bind(state)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.says_event("run.state", ("run", run), 1, json!({ "state": state }))
            .await
    }

    /// `count` commits, `ORDERS` and `ITEMS` in turn, put on the outbox together and all relayed.
    async fn commits(&self, count: i64) -> Fallible {
        let place = self.case.place;
        let mut tx = self.case.db.store.workspace(place.org, place.ws).await?;
        for n in 0..count {
            let event = NewEvent {
                id: Uuid::now_v7(),
                kind: "table.committed".to_owned(),
                workspace_id: Some(place.ws),
                subject_type: "table".to_owned(),
                subject_id: if n % 2 == 0 { ORDERS } else { ITEMS },
                seq: n + 1,
                actor: "{}".to_owned(),
                data: "{}".to_owned(),
                schema: 1,
            };
            append(&mut tx, &event).await?;
        }
        tx.commit().await?;
        let store = self.case.db.store.clone();
        let mut relay = self.relay.lock().await;
        let relay =
            relay.get_or_insert_with(|| Relay::new(store, Arc::new(SystemClock), Uuid::now_v7()));
        while matches!(relay.pass().await?, Pass::Stamped { more: true, .. }) {}
        Ok(())
    }

    async fn commit(&self, table: Uuid, seq: i64) -> Fallible {
        self.says_event("table.committed", ("table", table), seq, json!({}))
            .await
    }

    async fn file(&self, path: &str) -> Fallible {
        let data = json!({ "volume_id": VolumeId::from_uuid(VOLUME).to_string(), "path": path });
        self.says_event("file.written", ("file", Uuid::now_v7()), 1, data)
            .await
    }

    /// Ends the run that a trigger started.
    async fn ran(&self) -> Fallible {
        let job_run = *self.work.shop().queued.last().ok_or("nothing was queued")?;
        self.step(job_run).await?;
        self.step(job_run).await?;
        let asked = self.work.shop().asks.len() - 1;
        self.work.says(asked, "SUCCEEDED", vec![committed()])?;
        self.step(job_run).await?;
        assert_eq!(self.last("state").await?, "completed");
        Ok(())
    }

    /// Passes the least time between two starts.
    async fn later(&self) -> Fallible {
        self.sql("UPDATE pipeline_triggers SET last_fired_at = now() - interval '61 seconds'")
            .await
    }
}

fn updated(of: &str) -> Value {
    json!({
        "kind": "table_updated",
        "tables": ["main.sales.orders", "main.sales.items"],
        "of": of,
        "min_interval_seconds": 60,
    })
}

#[tokio::test]
async fn a_job_that_ends_as_asked_starts_one_run() -> Fallible {
    let (it, _) = heard(json!([{ "kind": "job_finished", "job": "nightly" }])).await?;
    assert_eq!(it.fire().await?, 0, "nothing has happened");

    it.job_ends(JOB, "failed").await?;
    it.job_ends(Uuid::from_u128(0x0002), "succeeded").await?;
    assert_eq!(it.fire().await?, 0, "another end, another job");

    it.job_ends(JOB, "succeeded").await?;
    assert_eq!(it.fire().await?, 1);
    assert_eq!(it.fire().await?, 0, "one event starts once");
    it.ran().await?;
    assert_eq!(it.fire().await?, 0);
    Ok(())
}

#[tokio::test]
async fn what_happened_before_a_trigger_was_set_is_not_heard() -> Fallible {
    let (it, _) = heard(json!([])).await?;
    it.commit(ORDERS, 1).await?;
    it.triggered(json!([updated("any_of")])).await?;
    assert_eq!(it.fire().await?, 0);
    Ok(())
}

#[tokio::test]
async fn a_table_update_waits_for_the_least_interval_and_is_kept() -> Fallible {
    let (it, _) = heard(json!([updated("any_of")])).await?;
    it.commit(ORDERS, 1).await?;
    assert_eq!(it.fire().await?, 1);
    it.ran().await?;

    it.commit(ITEMS, 1).await?;
    assert_eq!(it.fire().await?, 0, "too soon");
    it.later().await?;
    assert_eq!(it.fire().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_commit_to_a_branch_is_not_an_update() -> Fallible {
    let (it, _) = heard(json!([updated("any_of")])).await?;
    let data = json!({ "branch_id": Uuid::from_u128(9).to_string() });
    it.says_event("table.committed", ("table", ORDERS), 1, data)
        .await?;
    assert_eq!(it.fire().await?, 0);
    Ok(())
}

#[tokio::test]
async fn all_of_the_tables_have_to_be_updated() -> Fallible {
    let (it, _) = heard(json!([updated("all_of")])).await?;
    it.commit(ORDERS, 1).await?;
    assert_eq!(it.fire().await?, 0);
    it.commit(ORDERS, 2).await?;
    assert_eq!(it.fire().await?, 0, "the same table again");
    it.commit(ITEMS, 1).await?;
    assert_eq!(it.fire().await?, 1);
    Ok(())
}

#[tokio::test]
async fn a_backlog_longer_than_one_read_starts_one_run() -> Fallible {
    let (it, _) = heard(json!([updated("all_of")])).await?;
    // Both tables are in the first read of 1000 and in what follows it.
    it.commits(1_004).await?;
    assert_eq!(it.fire().await?, 1);
    it.ran().await?;
    it.later().await?;
    assert_eq!(it.fire().await?, 0, "the run covered the whole backlog");
    Ok(())
}

#[tokio::test]
async fn a_file_under_the_folder_that_fits_the_glob_starts_a_run() -> Fallible {
    let trigger =
        json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in", "glob": "*.csv" });
    let (it, _) = heard(json!([trigger])).await?;
    it.file("out/a.csv").await?;
    it.file("in/a.txt").await?;
    it.file("in/deeper/a.csv").await?;
    assert_eq!(it.fire().await?, 0);
    it.file("in/a.csv").await?;
    assert_eq!(it.fire().await?, 1);
    Ok(())
}

#[tokio::test]
async fn an_owner_who_no_longer_reads_the_source_starts_nothing() -> Fallible {
    let trigger = json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in" });
    let (it, world) = heard(json!([trigger])).await?;
    it.file("in/a.csv").await?;
    world.hidden.store(true, Ordering::SeqCst);
    assert_eq!(it.refused().await?.len(), 1);
    assert_eq!(it.refused().await?, Vec::<String>::new(), "said once");
    Ok(())
}

#[tokio::test]
async fn events_that_were_removed_unread_are_told() -> Fallible {
    let (it, _) = heard(json!([updated("any_of")])).await?;
    it.sql("UPDATE pipeline_triggers SET feed_lost = true")
        .await?;
    assert_eq!(
        it.refused().await?,
        ["Events that this trigger had not read were removed; nothing was started for them."]
    );
    Ok(())
}

#[tokio::test]
async fn a_source_that_the_setter_cannot_read_is_refused() -> Fallible {
    let (it, world) = heard(json!([])).await?;
    world.hidden.store(true, Ordering::SeqCst);
    for trigger in [
        json!({ "kind": "job_finished", "job": "nightly" }),
        updated("any_of"),
        json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in" }),
    ] {
        let answer = it.put(json!([trigger])).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
    }
    Ok(())
}

/// The tables of a pipeline's own datasets, also those it wrote before, start no run of it.
#[tokio::test]
async fn an_update_of_an_own_table_starts_no_run_and_cannot_be_a_trigger() -> Fallible {
    let (it, _) = heard(json!([updated("any_of")])).await?;
    it.sql(
        "UPDATE pipeline_datasets SET table_id = '00000000-0000-0000-0000-00000000000a', \
         former_table_ids = ARRAY['00000000-0000-0000-0000-00000000000b'::uuid]",
    )
    .await?;
    it.commit(ORDERS, 1).await?;
    it.commit(ITEMS, 2).await?;
    assert_eq!(it.fire().await?, 0);
    for table in ["main.sales.orders", "main.sales.items"] {
        let mut trigger = updated("any_of");
        trigger["tables"] = json!([table]);
        let answer = it.put(json!([trigger])).await?;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{}", answer.body);
        assert!(
            answer
                .body
                .to_string()
                .contains("that this pipeline writes"),
            "{}",
            answer.body
        );
    }

    it.sql("UPDATE pipeline_datasets SET table_id = gen_random_uuid(), former_table_ids = '{}'")
        .await?;
    it.commit(ORDERS, 3).await?;
    assert_eq!(it.fire().await?, 1);
    Ok(())
}
