// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The advice on the sizes of a workspace's computes, through the frame on a real Postgres. The gate lets every caller
//! through; who may call is the route table's, checked on the entry.

use std::error::Error;
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use jiff::tz::TimeZone;
use jiff::{Timestamp, ToSpan};
use krishiv_platform_api::access::{AccessCheck, CheckFuture, HoldsCheck, HoldsFuture};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::{
    ApiRouter, Caller, Credential, FrameConfig, Listener, RouteEntry, RouteTable,
};
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::size_advice::SIZE_ADVICE;
use krishiv_platform_cost::watch::{SizeStep, Sizes};
use krishiv_platform_store::TenantTx;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{ComputeId, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const GIB: i64 = 1 << 30;
const OOM: &str = "KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY";

struct Gate;

impl AccessCheck for Gate {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl HoldsCheck for Gate {
    fn holds<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _params: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}

/// Queries of one compute, on each of the days `days` of the window (0 is its first, 14 is today): `each` a day, the
/// first at 01:00 and one every `apart` seconds. As they stand they fit the next smaller size.
#[derive(Clone, Copy)]
struct Queries {
    days: (i32, i32),
    each: i32,
    apart: i32,
    seconds: i32,
    member: Option<&'static str>,
    peak: Option<i64>,
    cpu_seconds: i64,
    spill: i64,
    queued_seconds: i64,
    error: Option<&'static str>,
    replay: bool,
    ended_by: &'static str,
    reported_by: &'static str,
}

const FEW: Queries = Queries {
    days: (0, 13),
    each: 10,
    apart: 120,
    seconds: 60,
    member: Some("m-0"),
    peak: Some(GIB),
    cpu_seconds: 60,
    spill: 0,
    queued_seconds: 0,
    error: None,
    replay: false,
    ended_by: "engine",
    reported_by: "platform",
};

/// One more query, on day 5, at a time when no other runs.
const ONE: Queries = Queries {
    days: (5, 5),
    each: 1,
    ..FEW
};

/// One organization with a workspace. The clock is six days ahead, so that every day of the window has its partition of
/// `query_history`.
struct Side {
    org: Uuid,
    workspace: Uuid,
    admin: Uuid,
}

struct Fixture {
    db: TestDb,
    now: Timestamp,
    mine: Side,
}

impl Fixture {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let day = Timestamp::now()
            .to_zoned(TimeZone::UTC)
            .date()
            .checked_add(6.days())?;
        let now = day.at(12, 0, 0, 0).to_zoned(TimeZone::UTC)?.timestamp();
        let mine = side(&db, "o").await?;
        Ok(Self { db, now, mine })
    }

    async fn tx(&self) -> Result<TenantTx, Box<dyn Error>> {
        Ok(self
            .db
            .store
            .workspace(self.mine.org, self.mine.workspace)
            .await?)
    }

    /// The first day of the window.
    fn first(&self) -> Result<String, Box<dyn Error>> {
        let today = self.now.to_zoned(TimeZone::UTC).date();
        Ok(today.checked_sub(14.days())?.to_string())
    }

    /// A compute of size `M` that ran two hours on each day of the window, and `queries` on it.
    async fn compute(&self, name: &str, queries: &[Queries]) -> Result<Uuid, Box<dyn Error>> {
        self.compute_of(&self.mine, name, "M", queries).await
    }

    async fn compute_of(
        &self,
        side: &Side,
        name: &str,
        size: &str,
        queries: &[Queries],
    ) -> Result<Uuid, Box<dyn Error>> {
        let id = Uuid::new_v4();
        let mut tx = self.db.store.workspace(side.org, side.workspace).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, $4, $4, translate(left(replace($3::text, '-', ''), 26), '0189', 'ghij'), 'sql', $5, \
                     'interactive', 'local', '4.2', $6, $6)",
        )
        .bind(side.org)
        .bind(side.workspace)
        .bind(id)
        .bind(name)
        .bind(size)
        .bind(side.admin)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) \
             SELECT $1, $2, 'compute', $3::text, $4::text::date + d, $5, 8, 7200000000, 0 FROM generate_series(0, 13) d",
        )
        .bind(side.org)
        .bind(side.workspace)
        .bind(id)
        .bind(self.first()?)
        .bind(size)
        .execute(&mut *tx)
        .await?;
        for (batch, q) in (0_i32..).zip(queries) {
            // A batch after the first starts at 12:00, when none of the first runs.
            let hour = if batch == 0 { 1 } else { 11 + batch };
            sqlx::query(
                "INSERT INTO query_history (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
                 submitted_at, started_at, ended_at, queued_ns, wall_ns, cpu_ns, peak_memory_bytes, spill_bytes, \
                 error_class, result_cache_hit, seq, ended_by, reported_by) \
                 SELECT $1, $2, $3::text, 's', format('q%s-%s-%s', $4::int, d, n), $5, \
                        CASE WHEN $6::text IS NULL THEN 'finished' ELSE 'failed' END, \
                        at - $7::bigint * interval '1 second', at, at + $8::int * interval '1 second', \
                        $7::bigint * 1000000000, $8::bigint * 1000000000, $9::bigint * 1000000000, $10, $11, $6, \
                        $12, CASE $13 WHEN 'engine' THEN 1 END, $13, $14 \
                 FROM generate_series($15::int, $16::int) d, generate_series(0, $17::int - 1) n, \
                      LATERAL (SELECT ($18::text::date + d)::timestamp AT TIME ZONE 'UTC' \
                                      + $19::int * interval '1 hour' + n * $20::int * interval '1 second' AS at) t",
            )
            .bind(side.org)
            .bind(side.workspace)
            .bind(id)
            .bind(batch)
            .bind(q.member)
            .bind(q.error)
            .bind(q.queued_seconds)
            .bind(q.seconds)
            .bind(q.cpu_seconds)
            .bind(q.peak)
            .bind(q.spill)
            .bind(q.replay)
            .bind(q.ended_by)
            .bind(q.reported_by)
            .bind(q.days.0)
            .bind(q.days.1)
            .bind(q.each)
            .bind(self.first()?)
            .bind(hour)
            .bind(q.apart)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(id)
    }

    /// Runs `sql` in the workspace, with `$1` its organization, `$2` the workspace and `$3` `id`.
    async fn change(&self, sql: &'static str, id: Uuid) -> TestResult {
        let mut tx = self.tx().await?;
        sqlx::query(sql)
            .bind(self.mine.org)
            .bind(self.mine.workspace)
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn advice(&self) -> Result<Value, Box<dyn Error>> {
        let clock = Arc::new(ManualClock::at(self.now));
        let step = |name: &str, cores: u32, gib: u64| SizeStep {
            name: name.to_owned(),
            cores,
            memory_bytes: gib << 30,
            available: true,
        };
        let sizes = Sizes {
            cores: [("S", 4), ("M", 8), ("L", 16)]
                .map(|(name, cores)| (name.to_owned(), cores))
                .into(),
            rates: [("S", 10), ("M", 20), ("L", 40)]
                .map(|(name, rate)| (name.to_owned(), rate))
                .into(),
            steps: vec![
                step("S", 4, 8),
                step("M", 8, 16),
                step("L", 16, 32),
                step("XL", 32, 64),
            ],
        };
        let resource = Budgets::new(self.db.store.clone(), clock.clone(), Arc::new(Gate), sizes);
        let table =
            RouteTable::new(krishiv_platform_cost::entries()).map_err(|p| format!("{p:?}"))?;
        let router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Gate))
            .idempotency(Idempotency::new(self.db.store.clone(), clock))
            .authenticate(Extension(Caller {
                org_id: self.mine.org,
                principal_id: self.mine.admin,
            }));
        let app = krishiv_platform_cost::mount(router, &resource)
            .and_then(|r| r.finish(self.db.store.clone(), FrameConfig::default()))
            .map_err(|e| format!("{e:?}"))?;
        let ws = WorkspaceId::from_uuid(self.mine.workspace);
        let request = Request::builder()
            .uri(format!("/api/v1/w/{ws}/usage/size-advice"))
            .header("authorization", "Bearer test")
            .body(Body::empty())?;
        let response = app.oneshot(request).await?;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await?;
        let body: Value = serde_json::from_slice(&bytes)?;
        assert_eq!(status, StatusCode::OK, "{body}");
        Ok(body)
    }

    /// The computes with advice: their name, the advised size and the reason.
    async fn advised(&self) -> Result<Vec<[String; 3]>, Box<dyn Error>> {
        let body = self.advice().await?;
        let items = body["items"].as_array().ok_or("items")?;
        Ok(items
            .iter()
            .map(|item| {
                ["compute_name", "advised_size", "reason"]
                    .map(|key| item[key].as_str().unwrap_or_default().to_owned())
            })
            .collect())
    }
}

async fn side(db: &TestDb, name: &str) -> Result<Side, Box<dyn Error>> {
    let side = Side {
        org: Uuid::new_v4(),
        workspace: Uuid::new_v4(),
        admin: Uuid::new_v4(),
    };
    let mut tx = db.store.workspace(side.org, side.workspace).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(side.org)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', $3, 'local')",
    )
    .bind(side.org)
    .bind(side.workspace)
    .bind(name)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'a', 'a', 'a@x', 'a@x')",
    )
    .bind(side.org)
    .bind(side.admin)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(side)
}

fn found(expected: &[(&str, &str, &str)]) -> Vec<[String; 3]> {
    expected
        .iter()
        .map(|(name, size, reason)| [name, size, reason].map(|s| (*s).to_owned()))
        .collect()
}

#[test]
fn only_an_admin_may_ask() {
    assert!(matches!(
        SIZE_ADVICE.credential,
        Credential::Needs {
            verb: "manage",
            resource_kind: "workspace"
        }
    ));
}

#[tokio::test]
async fn the_answer_has_the_figures_and_what_it_saves_or_costs() -> TestResult {
    let f = Fixture::new().await?;
    let idle = f.compute("idle", &[FEW]).await?;
    let short = Queries {
        days: (2, 4),
        each: 2,
        spill: 5,
        ..FEW
    };
    let full = f.compute("full", &[FEW, short]).await?;
    f.change(
        "INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, \
         to_value, reason) VALUES ($1, $2, gen_random_uuid(), $3, now(), 'concurrency', 8, 4, 'spill')",
        full,
    )
    .await?;
    // Decided at the end of the window, so not in it.
    f.change(
        "INSERT INTO compute_auto_decisions (org_id, workspace_id, id, compute_id, decided_at, knob, from_value, \
         to_value, reason) VALUES ($1, $2, gen_random_uuid(), $3, \
                                   (date_trunc('day', now() AT TIME ZONE 'UTC') + interval '6 days') AT TIME ZONE 'UTC', \
                                   'concurrency', 4, 2, 'spill')",
        full,
    )
    .await?;
    f.change(
        "UPDATE computes SET mode = 'auto' WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        full,
    )
    .await?;
    let today = f.now.to_zoned(TimeZone::UTC).date();
    // 28 hours ran in the 14 days, so 60 in 30: 10 an hour less, or 20 more.
    assert_eq!(
        f.advice().await?,
        json!({
            "from": f.first()?,
            "to": today.yesterday()?.to_string(),
            "currency": null,
            "items": [
                {
                    "compute_id": ComputeId::from_uuid(full).to_string(), "compute_name": "full", "size": "M",
                    "advised_size": "L", "direction": "larger", "reason": "spill",
                    "figures": {
                        "queries": 146, "days_with_queries": 14, "days_short_of_memory": 3, "spilled_queries": 6,
                        "out_of_memory_aborts": 0, "peak_memory_bytes": null, "busiest_minute_cpu_ms": null
                    },
                    "concurrency_lowered_to": 4, "running_seconds": 100_800, "saving": null, "extra_cost": 1200
                },
                {
                    "compute_id": ComputeId::from_uuid(idle).to_string(), "compute_name": "idle", "size": "M",
                    "advised_size": "S", "direction": "smaller", "reason": "low_use",
                    "figures": {
                        "queries": 140, "days_with_queries": 14, "days_short_of_memory": 0, "spilled_queries": 0,
                        "out_of_memory_aborts": 0, "peak_memory_bytes": GIB, "busiest_minute_cpu_ms": 60_000
                    },
                    "concurrency_lowered_to": null, "running_seconds": 100_800, "saving": 600, "extra_cost": null
                }
            ]
        })
    );
    Ok(())
}

#[tokio::test]
async fn a_larger_size_needs_three_days_short_of_memory() -> TestResult {
    let f = Fixture::new().await?;
    let spilled = Queries { spill: 1, ..ONE };
    // The engine leaves the figures of an aborted query out, and the abort counts all the same.
    let aborted = Queries {
        error: Some(OOM),
        peak: None,
        ..ONE
    };
    let on = |days, q: Queries| Queries { days, ..q };
    f.compute("aborted three", &[FEW, on((1, 3), aborted)])
        .await?;
    f.compute("aborted two", &[FEW, on((1, 2), aborted)])
        .await?;
    f.compute("both", &[FEW, on((1, 2), spilled), on((7, 7), aborted)])
        .await?;
    f.compute("spilled three", &[FEW, on((1, 3), spilled)])
        .await?;
    f.compute("spilled two", &[FEW, on((1, 2), spilled)])
        .await?;
    f.compute_of(
        &f.mine,
        "to a size without a rate",
        "L",
        &[FEW, on((1, 3), spilled)],
    )
    .await?;
    f.compute_of(&f.mine, "at the largest", "XL", &[FEW, on((1, 3), spilled)])
        .await?;
    assert_eq!(
        f.advised().await?,
        found(&[
            ("aborted three", "L", "out_of_memory"),
            ("both", "L", "out_of_memory"),
            ("spilled three", "L", "spill"),
            ("to a size without a rate", "XL", "spill"),
        ])
    );
    let body = f.advice().await?;
    assert_eq!(body["items"][3]["extra_cost"], Value::Null);
    Ok(())
}

#[tokio::test]
async fn a_smaller_size_must_hold_what_ran_together() -> TestResult {
    let f = Fixture::new().await?;
    // Six at a time have 6 GiB, above 70 % of the 8 GiB of the smaller size; five have 5.
    let together = |each, member| Queries {
        days: (3, 3),
        each,
        apart: 0,
        member,
        cpu_seconds: 1,
        ..FEW
    };
    f.compute("five", &[FEW, together(5, Some("m-0"))]).await?;
    f.compute("six", &[FEW, together(6, Some("m-0"))]).await?;
    f.compute(
        "one after the other",
        &[
            FEW,
            Queries {
                days: (3, 3),
                each: 6,
                ..FEW
            },
        ],
    )
    .await?;
    // Without a member a query may have run on any.
    f.compute("six somewhere", &[FEW, together(6, None)])
        .await?;
    // 70 % of four cores is 168 s of CPU time in a minute.
    let busy = |cpu_seconds| Queries { cpu_seconds, ..ONE };
    f.compute("cpu 168", &[FEW, busy(168)]).await?;
    f.compute("cpu 169", &[FEW, busy(169)]).await?;
    f.compute_of(&f.mine, "at the smallest", "S", &[FEW])
        .await?;
    assert_eq!(
        f.advised().await?,
        found(&[
            ("cpu 168", "S", "low_use"),
            ("five", "S", "low_use"),
            ("one after the other", "S", "low_use"),
        ])
    );
    Ok(())
}

#[tokio::test]
async fn there_is_no_advice_when_the_figures_do_not_tell_it() -> TestResult {
    let f = Fixture::new().await?;
    f.compute("advised", &[FEW]).await?;
    // What says nothing about the size changes nothing: a replay, and a statement refused before it started ran
    // on no slot.
    let replay = Queries {
        replay: true,
        peak: None,
        ..ONE
    };
    f.compute("advised, with a replay", &[FEW, replay]).await?;

    let cases = [
        (
            "a wait",
            Queries {
                queued_seconds: 1,
                ..ONE
            },
        ),
        ("a spill", Queries { spill: 1, ..ONE }),
        (
            "an abort",
            Queries {
                error: Some(OOM),
                ..ONE
            },
        ),
        (
            "its own word",
            Queries {
                reported_by: "compute",
                ..ONE
            },
        ),
        // Eight of 148 are more than 5 %.
        (
            "missing figures",
            Queries {
                peak: None,
                each: 8,
                ..ONE
            },
        ),
        (
            "lost queries",
            Queries {
                ended_by: "platform",
                each: 8,
                ..ONE
            },
        ),
        // It ended on the day after the window, and most of it ran in the window.
        (
            "a spill at the end",
            Queries {
                days: (13, 13),
                seconds: 50_000,
                spill: 1,
                ..ONE
            },
        ),
        (
            "a wait at the end",
            Queries {
                days: (13, 13),
                seconds: 50_000,
                queued_seconds: 1,
                ..ONE
            },
        ),
    ];
    for (name, query) in cases {
        f.compute(name, &[FEW, query]).await?;
    }
    f.compute("few queries", &[Queries { each: 7, ..FEW }])
        .await?;
    f.compute(
        "few days",
        &[Queries {
            days: (0, 3),
            each: 40,
            ..FEW
        }],
    )
    .await?;
    f.compute("no queries", &[]).await?;

    for (name, sql) in [
        (
            "another size before",
            "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
             quantity_us, final_us) SELECT org_id, workspace_id, dimension, value, min(day), 'S', 4, 1, 0 \
             FROM usage_day_sums WHERE org_id = $1 AND workspace_id = $2 AND value = $3::uuid::text GROUP BY 1, 2, 3, 4",
        ),
        (
            "no hours",
            "DELETE FROM usage_day_sums WHERE org_id = $1 AND workspace_id = $2 AND value = $3::uuid::text",
        ),
        (
            "deleted",
            "UPDATE computes SET deleted_at = now(), desired_state = 'stopped', start_refusal = 'deleted' \
             WHERE org_id = $1 AND workspace_id = $2 AND id = $3",
        ),
        (
            "a query still runs",
            "INSERT INTO query_live (org_id, workspace_id, compute_id, session_id, query_id, member_id, state, \
             started_at, seq) VALUES ($1, $2, $3::uuid::text, 's', 'live', 'm-0', 'running', now(), 1)",
        ),
        (
            "a pipeline ran on it",
            "WITH p AS (INSERT INTO pipelines (org_id, workspace_id, id, name, name_key, owner_principal, storage_uri, \
                                               current_version_id, created_by) \
                        VALUES ($1, $2, $3, 'p', 'p', $3, 's3://p', $3, $3) RETURNING id), \
                  v AS (INSERT INTO pipeline_versions (org_id, workspace_id, id, pipeline_id, number, files, source, \
                                                       created_by) \
                        SELECT $1, $2, $3, id, 1, '[]', 'api', $3 FROM p) \
             INSERT INTO updates (org_id, workspace_id, id, pipeline_id, job_run_id, trigger_kind, requested_by, \
                                  request_id, compute_id, state, started_at, ended_at, settled_at) \
             SELECT $1, $2, $3, id, $3, 'manual', $3, $3, $3, 'completed', now(), now(), now() FROM p",
        ),
    ] {
        let id = f.compute(name, &[FEW]).await?;
        f.change(sql, id)
            .await
            .map_err(|e| format!("{name}: {e}"))?;
    }
    assert_eq!(
        f.advised().await?,
        found(&[
            ("advised", "S", "low_use"),
            ("advised, with a replay", "S", "low_use"),
        ])
    );

    // A history kept for a shorter time than the window is not all of it.
    f.change(
        "INSERT INTO retention_settings (org_id, workspace_id, class, days, set_by) \
         SELECT $1, $2, 'history', 13, $3::uuid::text",
        f.mine.admin,
    )
    .await?;
    assert_eq!(f.advised().await?, found(&[]));
    Ok(())
}

#[tokio::test]
async fn the_computes_of_another_organization_are_not_in_the_answer() -> TestResult {
    let f = Fixture::new().await?;
    let other = side(&f.db, "p").await?;
    f.compute_of(&other, "theirs", "M", &[FEW]).await?;
    assert_eq!(f.advised().await?, found(&[]));
    f.compute("mine", &[FEW]).await?;
    assert_eq!(f.advised().await?, found(&[("mine", "S", "low_use")]));
    Ok(())
}
