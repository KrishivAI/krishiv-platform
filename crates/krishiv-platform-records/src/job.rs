// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which job pays for a query's time (CO-1): the one of its record, when the query ran as the principal its run acts as. Anything else in that session is charged to its own
//! principal and to no job.

use std::collections::BTreeMap;

use krishiv_platform_store::records::job_query::principal;
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{PlatformId as _, RunId};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

/// The runs some queries name, each with the principal it acts as, in the two forms a query's record holds it: the
/// platform's id (`usr_…`, `sp_…`), and the bare UUID the engine reports, which the platform sends it as the act-as user.
#[derive(Debug, Default)]
pub(crate) struct Runs(BTreeMap<String, [String; 2]>);

impl Runs {
    /// The runs that `found` names in `job_run_id`. One that is gone, or that is no run's id, is not among them.
    pub(crate) async fn of(
        tx: &mut TenantTx,
        org: Uuid,
        workspace: Uuid,
        found: &[PgRow],
    ) -> Result<Self, StoreError> {
        let mut ids = Vec::new();
        for row in found {
            let run: Option<&str> = row.try_get("job_run_id")?;
            ids.extend(
                run.and_then(|id| id.parse::<RunId>().ok())
                    .map(|id| id.as_uuid()),
            );
        }
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            return Ok(Self::default());
        }
        let rows: Vec<(Uuid, Uuid, String)> = sqlx::query_as(
            "SELECT r.id, p.id, p.kind FROM runs r JOIN principals p ON p.org_id = r.org_id AND p.id = r.run_as_principal \
             WHERE r.org_id = $1 AND r.workspace_id = $2 AND r.id = ANY($3)",
        )
        .bind(org)
        .bind(workspace)
        .bind(ids)
        .fetch_all(&mut **tx)
        .await?;
        Ok(Self(
            rows.into_iter()
                .filter_map(|(run, run_as, kind)| {
                    let (id, _) = principal(Some(&kind), run_as)?;
                    Some((RunId::from_uuid(run).to_string(), [id, run_as.to_string()]))
                })
                .collect(),
        ))
    }

    /// The job and the run of the query `found`, when they pay for it.
    pub(crate) fn pays(&self, found: &PgRow) -> Result<Option<(String, String)>, StoreError> {
        let text = |column: &str| found.try_get::<Option<String>, _>(column);
        let (Some(job), Some(run)) = (text("job_id")?, text("job_run_id")?) else {
            return Ok(None);
        };
        let ran_as = text("principal_id")?;
        let own = self
            .0
            .get(&run)
            .zip(ran_as)
            .is_some_and(|(run_as, ran_as)| run_as.contains(&ran_as));
        Ok(own.then_some((job, run)))
    }
}
