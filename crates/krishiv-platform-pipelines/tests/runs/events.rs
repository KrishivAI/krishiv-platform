// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Triggers that hear the outbox: a job that ended, a table that was updated and a file that arrived, with events
//! as their writers put them there.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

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

use super::transfer::{as_owner, moved, reassigned, resumed_by, someone};
use super::{Held, Running, committed, setup};
use crate::common::{Fallible, app, pipelines, send};

const JOB: Uuid = Uuid::from_u128(0x0001);
const ORDERS: Uuid = Uuid::from_u128(0x000a);
const ITEMS: Uuid = Uuid::from_u128(0x000b);
const VOLUME: Uuid = Uuid::from_u128(0x0100);

/// One job, two tables and one volume, which everybody reads until `hidden` is set.
#[derive(Clone, Default)]
struct World {
    hidden: Arc<AtomicBool>,
    /// The next answer to whether somebody may read is kept back until it is let go.
    held: Arc<Mutex<Option<Arc<Held>>>>,
}

impl World {
    async fn waited(&self) -> bool {
        let seen = self.seen();
        let held = self
            .held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(held) = held {
            held.asked.notify_one();
            held.let_go.notified().await;
        }
        seen
    }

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
        Box::pin(async move { Ok(self.waited().await) })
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
async fn an_event_starts_nothing_before_the_owner_agreed() -> Fallible {
    let trigger = json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in" });
    let (it, _world) = heard(json!([trigger])).await?;
    it.sql("UPDATE pipelines SET owner_unasked = true").await?;
    it.file("in/a.csv").await?;
    assert_eq!(it.fire().await?, 0);
    assert!(it.work.shop().queued.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_new_owner_is_asked_about_before_an_event_starts_their_run() -> Fallible {
    let trigger = json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in" });
    let (it, world) = heard(json!([trigger])).await?;
    let ana = someone(&it, "person", "active", true).await?;
    it.file("in/a.csv").await?;
    let held = Arc::new(Held::default());
    *world.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&held));
    let (fired, given) = tokio::join!(it.fire(), async {
        // The owner before may read it. Before that is used, the pipeline is the new owner's, who started it.
        held.asked.notified().await;
        let done = async {
            moved(&it, ana).await?;
            let own = as_owner(&it, ana)?;
            let resumed = send(&own, "POST", &it.case.at(":resume"), None).await?;
            assert_eq!(resumed.body["state"], "active", "{}", resumed.body);
            Fallible::Ok(())
        }
        .await;
        held.let_go.notify_one();
        done
    });
    given?;
    assert_eq!(fired?, 0);
    world.hidden.store(true, Ordering::SeqCst);
    assert_eq!(
        it.refused().await?.len(),
        1,
        "the new owner was asked about"
    );
    Ok(())
}

#[tokio::test]
async fn what_the_owner_before_was_refused_takes_no_event_from_the_new_one() -> Fallible {
    for resumes_at_once in [true, false] {
        let trigger = json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in" });
        let (it, world) = heard(json!([trigger])).await?;
        let ana = someone(&it, "person", "active", true).await?;
        it.file("in/a.csv").await?;
        world.hidden.store(true, Ordering::SeqCst);
        let held = Arc::new(Held::default());
        *world.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&held));
        let (told, given) = tokio::join!(it.refused(), async {
            // The owner before may not read it. Before that is noted, the pipeline is the new owner's, who may.
            held.asked.notified().await;
            let done = async {
                moved(&it, ana).await?;
                world.hidden.store(false, Ordering::SeqCst);
                if resumes_at_once {
                    resumed_by(&it, ana).await?;
                }
                Fallible::Ok(())
            }
            .await;
            held.let_go.notify_one();
            done
        });
        given?;
        assert_eq!(told?, Vec::<String>::new(), "{resumes_at_once}");
        if !resumes_at_once {
            resumed_by(&it, ana).await?;
        }
        assert_eq!(it.fire().await?, 1, "{resumes_at_once}");
    }
    Ok(())
}

#[tokio::test]
async fn a_refusal_of_an_owner_in_between_takes_no_event_from_the_one_who_has_it_again() -> Fallible
{
    let trigger = |seconds: i64| {
        json!({ "kind": "file_arrived", "path": "/Volumes/main/raw/landing/in",
                "min_interval_seconds": seconds })
    };
    let (it, world) = heard(json!([trigger(60), trigger(120)])).await?;
    it.owned().await?;
    let maker = it.case.maker.principal_id;
    let ana = someone(&it, "person", "active", true).await?;
    it.file("in/a.csv").await?;
    let hold = || {
        let held = Arc::new(Held::default());
        *world.held.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&held));
        held
    };
    let first = hold();
    let (told, given) = tokio::join!(it.refused(), async {
        // The pass found both triggers while the pipeline was the maker's. Ana has it when the second is asked about,
        // and may not read it; before that is noted, the maker has it again.
        first.asked.notified().await;
        let second = hold();
        let done = async {
            moved(&it, ana).await?;
            resumed_by(&it, ana).await?;
            world.hidden.store(true, Ordering::SeqCst);
            first.let_go.notify_one();
            second.asked.notified().await;
            world.hidden.store(false, Ordering::SeqCst);
            reassigned(&it, ana, maker).await?;
            resumed_by(&it, maker).await
        }
        .await;
        first.let_go.notify_one();
        second.let_go.notify_one();
        done
    });
    given?;
    assert_eq!(told?, Vec::<String>::new());
    assert_eq!(
        it.texts("SELECT coalesce(last_error, '-') FROM pipeline_triggers")
            .await?,
        ["-", "-"]
    );
    assert_eq!(it.fire().await?, 1);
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
