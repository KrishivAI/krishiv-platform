// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a job's run executes (the jobs specification, section 8): [`JobPlacement`], the scheduler's
//! [`ComputePlacement`] over the compute manager and the access decision.
//!
//! | The job says | The run executes on | Line recorded |
//! |---|---|---:|
//! | `shared:<name>` | that compute, if the run-as identity holds `RUN` on it; a stopped one is started | 1 |
//! | `job:<size>` | a job compute of that size, made for the run | 1 |
//! | `auto` | a job compute of the smallest available size | 5 |
//!
//! A job compute belongs to the run-as identity, which may then use it. So it is made or started only while that
//! identity is active and holds `RUN` in the workspace: the run of a person who left, or of a disabled principal,
//! is refused here. A run whose compute exists keeps it when its size is no longer offered.
//!
//! The specification's lines 2 to 4 (a small run on a shared compute) need a run's history and the engine's
//! resource groups, and are not built: `auto` always takes a job compute, the answer that disturbs nobody.
//!
//! A start that the gate refuses is a wait the run page shows (`compute_refused`, or `quota`), never a failed pass.

use std::sync::Arc;

use krishiv_platform_api::Caller;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::placement::{
    ComputePlacement, HeldCompute, HeldFuture, PlaceFuture, Placement, PlacementRequest,
    PlacementWait, ReleaseFuture,
};
use krishiv_platform_computes::claims::ComputeKey;
use krishiv_platform_computes::compute_api::{
    ComputeApi, JobRefused, MOST_JOB_COMPUTES, NewJobCompute, Started,
};
use krishiv_platform_computes::refusal::{GateRefusal, StartRefusal};
use krishiv_platform_computes::statement_api::{RunDecision, StatementAccess as _};
use krishiv_platform_types::ApiError;
use krishiv_platform_types::clock::Clock;

use crate::statement_access::DecisionStatements;

/// The line of a compute the job names.
const NAMED: i16 = 1;
/// The line of a job compute nobody named.
const OWN: i16 = 5;

/// The scheduler's placement of runs.
#[derive(Debug, Clone)]
pub struct JobPlacement {
    computes: ComputeApi,
    access: DecisionStatements,
}

impl JobPlacement {
    /// Over `computes`; a refused `RUN` is recorded in the minute of `clock`.
    #[must_use]
    pub fn new(computes: ComputeApi, clock: Arc<dyn Clock>) -> Self {
        let access = DecisionStatements::new(computes.store.clone(), clock);
        Self { computes, access }
    }

    async fn answer(&self, run: &PlacementRequest) -> Result<Placement, ApiError> {
        let caller = Caller {
            org_id: run.org_id,
            principal_id: run.run_as,
        };
        if let Some(name) = run.compute.strip_prefix("shared:") {
            return self.shared(run, &caller, name).await;
        }
        let (size, rule) = match run.compute.strip_prefix("job:") {
            Some(size) => (Some(size), NAMED),
            None => (self.smallest(), OWN),
        };
        if !self.access.runs_in(&caller, run.workspace_id).await? {
            let no_run = "the run-as identity may not run in this workspace".to_owned();
            // Recorded when the run starts to wait on it, not at each pass after.
            if run.waiting_on.as_ref() != Some(&no_run) {
                self.access
                    .record_no_run_in(&caller, run.workspace_id)
                    .await?;
            }
            return Ok(refused(no_run));
        }
        let outside = self.access.outside(&caller).await?;
        let made = self
            .computes
            .start_made_job_compute(
                run.org_id,
                run.workspace_id,
                run.run_id,
                run.run_as,
                &outside,
            )
            .await?;
        if let Some(started) = made {
            return Ok(placement(started, rule, "the run's job compute"));
        }
        let Some(size) = size.filter(|s| self.computes.rules.sizes.for_new(s).is_ok()) else {
            let holder = size.map_or_else(
                || "no size is available".to_owned(),
                |s| format!("the size {s} is not offered"),
            );
            return Ok(refused(holder));
        };
        let started = self
            .computes
            .make_job_compute(&NewJobCompute {
                org_id: run.org_id,
                workspace_id: run.workspace_id,
                run_id: run.run_id,
                run_as: run.run_as,
                size,
                outside,
            })
            .await?;
        Ok(placement(
            started,
            rule,
            &format!("a job compute of size {size}"),
        ))
    }

    async fn shared(
        &self,
        run: &PlacementRequest,
        caller: &Caller,
        name: &str,
    ) -> Result<Placement, ApiError> {
        let gone = || refused(format!("no compute is named {name}"));
        let Some(compute_id) = self
            .computes
            .named_compute(run.org_id, run.workspace_id, name)
            .await?
        else {
            return Ok(gone());
        };
        let no_run = format!("the run-as identity has no RUN on {name}");
        let decision = match self
            .access
            .may_run(caller, run.workspace_id, compute_id)
            .await?
        {
            // Recorded when the run starts to wait on it, not at each pass after.
            RunDecision::Denied { .. } if run.waiting_on.as_ref() != Some(&no_run) => {
                self.access
                    .run(caller, &Recorder::default(), run.workspace_id, compute_id)
                    .await?
            }
            decision => decision,
        };
        match decision {
            RunDecision::Allowed { .. } => {}
            RunDecision::Hidden => return Ok(gone()),
            RunDecision::Denied { .. } => return Ok(refused(no_run)),
        }
        let key = ComputeKey {
            org_id: run.org_id,
            workspace_id: run.workspace_id,
            compute_id,
        };
        let outside = self.access.outside(caller).await?;
        let started = self.computes.start_for_job(&key, &outside).await?;
        Ok(placement(started, NAMED, name))
    }

    /// The smallest size a new compute may have.
    fn smallest(&self) -> Option<&str> {
        self.computes
            .rules
            .sizes
            .all()
            .iter()
            .filter(|s| s.available)
            .min_by_key(|s| (s.cpu, s.memory_bytes))
            .map(|s| s.name.as_str())
    }
}

fn refused(holder: String) -> Placement {
    Placement::Wait {
        reason: PlacementWait::ComputeRefused,
        holder,
    }
}

/// The answer to a start of `what`.
fn placement(started: Started, rule: i16, what: &str) -> Placement {
    let why = match started {
        Ok(compute_id) => return Placement::On { compute_id, rule },
        Err(why) => why,
    };
    let (reason, holder) = match why {
        JobRefused::Limit => (
            PlacementWait::Quota,
            format!("the workspace has {MOST_JOB_COMPUTES} job computes"),
        ),
        JobRefused::Busy => (
            PlacementWait::Quota,
            "the queue of compute starts is full".to_owned(),
        ),
        JobRefused::Gate(GateRefusal::Stopped(word)) => {
            let reason = if word == StartRefusal::Quota {
                PlacementWait::Quota
            } else {
                PlacementWait::ComputeRefused
            };
            (reason, format!("{what}: {word}"))
        }
        JobRefused::Gate(other) => (
            PlacementWait::ComputeRefused,
            format!("{what}: {}", other.error_class()),
        ),
    };
    Placement::Wait { reason, holder }
}

impl ComputePlacement for JobPlacement {
    fn place<'a>(&'a self, run: &'a PlacementRequest) -> PlaceFuture<'a> {
        Box::pin(self.answer(run))
    }

    fn held(&self) -> HeldFuture<'_> {
        Box::pin(async move {
            let computes = self.computes.job_computes().await?;
            Ok(computes
                .into_iter()
                .map(|c| HeldCompute {
                    org_id: c.key.org_id,
                    workspace_id: c.key.workspace_id,
                    run_id: c.run_id,
                })
                .collect())
        })
    }

    fn release<'a>(&'a self, held: &'a HeldCompute) -> ReleaseFuture<'a> {
        Box::pin(
            self.computes
                .remove_job_compute(held.org_id, held.workspace_id, held.run_id),
        )
    }
}

#[cfg(test)]
mod tests {
    use krishiv_platform_computes::compute_api::ComputeRules;
    use krishiv_platform_computes::settings::{IdleRange, WorkspaceDefaults};
    use krishiv_platform_computes::sizes::SizeList;
    use krishiv_platform_testkit::TestDb;
    use krishiv_platform_types::clock::SystemClock;
    use uuid::Uuid;

    use super::*;
    use crate::computes_mount::RoleComputes;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct World {
        db: TestDb,
        org: Uuid,
        ws: Uuid,
        owner: Uuid,
        outsider: Uuid,
        placement: JobPlacement,
    }

    fn label() -> String {
        // 26 letters of the label's alphabet.
        Uuid::new_v4()
            .as_u128()
            .to_string()
            .chars()
            .chain(std::iter::repeat('0'))
            .take(26)
            .map(|c| char::from(b'a' + c.to_digit(10).map_or(0, |d| u8::try_from(d).unwrap_or(0))))
            .collect()
    }

    impl World {
        async fn new() -> Result<Self, Box<dyn std::error::Error>> {
            let db = TestDb::new().await?;
            let (org, ws) = (Uuid::new_v4(), Uuid::new_v4());
            let (owner, outsider) = (Uuid::new_v4(), Uuid::new_v4());
            let mut tx = db.store.organization(org).await?;
            sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
                .bind(org)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'wslabel')")
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
                 VALUES ($1, $2, 'w', 'w', 'wslabel', 'local')",
            )
            .bind(org)
            .bind(ws)
            .execute(&mut *tx)
            .await?;
            for (id, name) in [(owner, "a"), (outsider, "b")] {
                sqlx::query(
                    "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
                     VALUES ($1, $2, 'person', $3, $3, $3, $3)",
                )
                .bind(org)
                .bind(id)
                .bind(name)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            let mut tx = db.store.workspace(org, ws).await?;
            sqlx::query(
                "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
                 VALUES ($1, $2, $3, $3)",
            )
            .bind(org)
            .bind(ws)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, $3, 'viewer', $3)",
            )
            .bind(org)
            .bind(ws)
            .bind(owner)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            let rules = ComputeRules {
                sizes: SizeList::open_default(),
                idle: IdleRange::up_to(86_400)?,
                idle_defaults: WorkspaceDefaults::default(),
                engines: None,
                backends: vec!["local".to_owned()],
                spark_version: "4.1".to_owned(),
                label,
                admission: krishiv_platform_computes::admission::Admission::default(),
            };
            let access = Arc::new(RoleComputes::new(db.store.clone()));
            let api = ComputeApi::new(db.store.clone(), access, rules);
            let placement = JobPlacement::new(api, Arc::new(SystemClock));
            Ok(Self {
                db,
                org,
                ws,
                owner,
                outsider,
                placement,
            })
        }

        /// A shared compute the owner made, stopped when `stop_reason` says why.
        async fn shared(&self, name: &str, stop_reason: Option<&str>) -> TestResult {
            let id = Uuid::new_v4();
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            sqlx::query(
                "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, \
                 profile, backend, spark_version, idle_timeout, owner_principal, created_by, desired_state, \
                 stop_reason) VALUES ($1, $2, $3, $4, $4, $5, 'shared', 'S', 'sql', 'local', '4.1', 600, $6, $6, \
                 CASE WHEN $7::text IS NULL THEN 'running' ELSE 'stopped' END, $7)",
            )
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .bind(name)
            .bind(label())
            .bind(self.owner)
            .bind(stop_reason)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO compute_claims (org_id, workspace_id, compute_id) VALUES ($1, $2, $3)",
            )
            .bind(self.org)
            .bind(self.ws)
            .bind(id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }

        async fn place(&self, run_as: Uuid, compute: &str) -> Result<Placement, String> {
            self.place_run(&self.request(run_as, compute)).await
        }

        fn request(&self, run_as: Uuid, compute: &str) -> PlacementRequest {
            PlacementRequest {
                org_id: self.org,
                workspace_id: self.ws,
                run_id: Uuid::now_v7(),
                run_as,
                compute: compute.to_owned(),
                waiting_on: None,
            }
        }

        async fn denials(&self) -> Result<i64, Box<dyn std::error::Error>> {
            let mut tx = self.db.store.workspace(self.org, self.ws).await?;
            let count =
                sqlx::query_scalar("SELECT count(*) FROM audit_records WHERE outcome = 'denied'")
                    .fetch_one(&mut *tx)
                    .await?;
            Ok(count)
        }

        async fn place_run(&self, request: &PlacementRequest) -> Result<Placement, String> {
            self.placement
                .place(request)
                .await
                .map_err(|e| format!("{e:?}"))
        }
    }

    fn wait(holder: &str) -> Placement {
        refused(holder.to_owned())
    }

    #[tokio::test]
    async fn a_named_shared_compute_is_used_only_with_run_and_only_if_it_may_start() -> TestResult {
        let w = World::new().await?;
        w.shared("etl", None).await?;
        w.shared("idle", Some("IdleStop")).await?;
        w.shared("off", Some("Spec")).await?;
        for name in ["shared:etl", "shared:idle"] {
            let on = w.place(w.owner, name).await?;
            assert!(
                matches!(on, Placement::On { rule: 1, .. }),
                "{name}: {on:?}"
            );
        }
        assert_eq!(
            w.place(w.owner, "shared:off").await?,
            wait("off: stopped_by_user")
        );
        assert_eq!(
            w.place(w.owner, "shared:none").await?,
            wait("no compute is named none")
        );
        let other = w.place(w.outsider, "shared:etl").await?;
        assert!(
            matches!(
                other,
                Placement::Wait {
                    reason: PlacementWait::ComputeRefused,
                    ..
                }
            ),
            "{other:?}"
        );
        Ok(())
    }

    #[tokio::test]
    async fn auto_and_job_sizes_make_a_compute_for_the_run_and_release_removes_it() -> TestResult {
        let w = World::new().await?;
        let auto = w.place(w.owner, "auto").await?;
        assert!(matches!(auto, Placement::On { rule: 5, .. }), "{auto:?}");
        let named = w.place(w.owner, "job:L").await?;
        assert!(matches!(named, Placement::On { rule: 1, .. }), "{named:?}");
        assert_eq!(
            w.place(w.owner, "job:XXL").await?,
            wait("the size XXL is not offered")
        );

        let held = w.placement.held().await.map_err(|e| format!("{e:?}"))?;
        assert_eq!(held.len(), 2);
        for compute in &held {
            w.placement
                .release(compute)
                .await
                .map_err(|e| format!("{e:?}"))?;
        }
        assert!(
            w.placement
                .held()
                .await
                .map_err(|e| format!("{e:?}"))?
                .is_empty()
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_run_as_identity_without_rights_or_not_active_gets_no_job_compute() -> TestResult {
        let w = World::new().await?;
        let no = wait("the run-as identity may not run in this workspace");
        assert_eq!(w.place(w.outsider, "auto").await?, no);
        assert_eq!(w.denials().await?, 1);
        let mut waiting = w.request(w.outsider, "auto");
        waiting.waiting_on = Some("the run-as identity may not run in this workspace".to_owned());
        assert_eq!(w.place_run(&waiting).await?, no);
        assert_eq!(w.denials().await?, 1);
        let run = w.request(w.owner, "job:S");
        let on = w.place_run(&run).await?;
        assert!(matches!(on, Placement::On { .. }), "{on:?}");
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
            .bind(w.owner)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // Neither a new compute nor the one the run has.
        assert_eq!(w.place_run(&run).await?, no);
        assert_eq!(w.place(w.owner, "job:S").await?, no);
        assert_eq!(
            w.placement
                .held()
                .await
                .map_err(|e| format!("{e:?}"))?
                .len(),
            1
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_run_keeps_the_compute_made_for_it_when_its_size_is_not_offered() -> TestResult {
        let w = World::new().await?;
        let mut run = w.request(w.owner, "job:S");
        let on = w.place_run(&run).await?;
        run.compute = "job:XXL".to_owned();
        assert_eq!(w.place_run(&run).await?, on);
        Ok(())
    }

    #[tokio::test]
    async fn a_refused_run_is_recorded_when_the_run_starts_to_wait_on_it() -> TestResult {
        let w = World::new().await?;
        w.shared("etl", None).await?;
        let mut run = w.request(w.outsider, "shared:etl");
        // An organization admin without a workspace role sees the compute and is refused RUN.
        let mut tx = w.db.store.organization(w.org).await?;
        sqlx::query(
            "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) \
             VALUES ($1, $2, 'org_admin', $2)",
        )
        .bind(w.org)
        .bind(w.outsider)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let first = w.place_run(&run).await?;
        assert_eq!(first, wait("the run-as identity has no RUN on etl"));
        assert_eq!(w.denials().await?, 1);
        run.waiting_on = Some("the run-as identity has no RUN on etl".to_owned());
        assert_eq!(w.place_run(&run).await?, first);
        assert_eq!(w.denials().await?, 1);
        Ok(())
    }

    #[test]
    fn a_refused_start_says_what_holds_it() {
        let stopped = |word| Err(JobRefused::Gate(GateRefusal::Stopped(word)));
        let quota = |holder: &str| Placement::Wait {
            reason: PlacementWait::Quota,
            holder: holder.to_owned(),
        };
        assert_eq!(
            placement(stopped(StartRefusal::Quota), 1, "etl"),
            quota("etl: quota")
        );
        assert_eq!(
            placement(stopped(StartRefusal::SpendingCap), 1, "etl"),
            wait("etl: spending_cap")
        );
        assert_eq!(
            placement(Err(JobRefused::Limit), 5, "x"),
            quota("the workspace has 500 job computes")
        );
        let workload = placement(
            Err(JobRefused::Gate(GateRefusal::WorkloadNotAllowed)),
            1,
            "w",
        );
        assert_eq!(workload, wait("w: KRISHIV_COMPUTE_WORKLOAD_NOT_ALLOWED"));
    }
}
