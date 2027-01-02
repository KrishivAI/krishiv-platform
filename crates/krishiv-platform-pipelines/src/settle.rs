// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Where a deploy stands: the rows of the platform against the engine's live version.
//!
//! A deploy can end between any two of its steps. Whoever takes the pipeline's deploy lock next, a deploy or the
//! sweeper, settles what is left before anything else. Settling never deploys.

use std::collections::BTreeMap;

use krishiv_platform_api::store_error;
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::ApiError;
use serde_json::{Value, json};
use sqlx::Row as _;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::checks::{internal, sql_error};
use crate::deploy::{Deploys, VERSION_DIVERGED};
use crate::pipelines::Pipelines;
use crate::seams::{Decision, Deployed, Subject};

/// The class of a deploy that ended before the engine had it.
pub const DEPLOY_NOT_SENT: &str = "KRISHIV_PIPELINE_DEPLOY_INTERRUPTED";

/// A version that was given to the engine, or was about to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    pub(crate) id: Uuid,
    pub(crate) number: i32,
    pub(crate) state: String,
    /// The last step known to be done; 2 also means that the engine may have been asked.
    pub(crate) step: i16,
    pub(crate) deploy_id: Option<Uuid>,
    pub(crate) parent: Option<u64>,
    pub(crate) engine_version: Option<u64>,
    pub(crate) fingerprint: Option<String>,
    pub(crate) plan: Option<Value>,
    pub(crate) decisions: BTreeMap<String, Decision>,
    pub(crate) deployed_by: Option<Uuid>,
    /// The pipeline's owner when its deploy began. None where the server did not write it.
    pub(crate) owner: Option<Uuid>,
    pub(crate) step_error: Option<Value>,
}

/// The columns [`Version::of`] reads.
pub(crate) const STANDING_COLUMNS: &str = "id, number, state, deploy_step, deploy_id, parent_engine_version, \
     engine_version, graph_fingerprint, plan, decisions, deployed_by, owner_principal, step_error";

impl Version {
    pub(crate) fn of(row: &PgRow) -> Result<Self, ApiError> {
        let number = |column: &str| -> Result<Option<u64>, ApiError> {
            let text: Option<String> = row.try_get(column).map_err(sql_error)?;
            text.map(|text| {
                text.parse()
                    .map_err(|_| internal("a stored engine version is not a number"))
            })
            .transpose()
        };
        let decisions: Option<Value> = row.try_get("decisions").map_err(sql_error)?;
        Ok(Self {
            id: row.try_get("id").map_err(sql_error)?,
            number: row.try_get("number").map_err(sql_error)?,
            state: row.try_get("state").map_err(sql_error)?,
            step: row.try_get("deploy_step").map_err(sql_error)?,
            deploy_id: row.try_get("deploy_id").map_err(sql_error)?,
            parent: number("parent_engine_version")?,
            engine_version: number("engine_version")?,
            fingerprint: row.try_get("graph_fingerprint").map_err(sql_error)?,
            plan: row.try_get("plan").map_err(sql_error)?,
            decisions: decisions
                .map(serde_json::from_value)
                .transpose()
                .map_err(|_| internal("stored decisions are not decisions"))?
                .unwrap_or_default(),
            deployed_by: row.try_get("deployed_by").map_err(sql_error)?,
            owner: row.try_get("owner_principal").map_err(sql_error)?,
            step_error: row.try_get("step_error").map_err(sql_error)?,
        })
    }
}

/// What the engine's live version says about a pending version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The engine does not have it, so it can end as failed.
    NotSent,
    /// The engine has it.
    Deployed,
    /// The engine has something else, or nothing tells the two apart: a person decides.
    Unknown,
}

/// Judges `pending` by the engine's `live` version; `before` is the platform's live row.
pub(crate) fn verdict(
    pending: &Version,
    before: Option<&Version>,
    live: Option<&Deployed>,
) -> Verdict {
    if pending.step < 2 {
        // The engine is only asked after step 2 is written.
        return Verdict::NotSent;
    }
    let Some(live) = live else {
        return if pending.step == 2 && pending.parent.is_none() {
            Verdict::NotSent
        } else {
            Verdict::Unknown
        };
    };
    if pending.step > 2 {
        return if pending.engine_version == Some(live.version) {
            Verdict::Deployed
        } else {
            Verdict::Unknown
        };
    }
    if live.deploy_id.is_some() && live.deploy_id == pending.deploy_id {
        return Verdict::Deployed;
    }
    if pending.parent == Some(live.version) {
        return Verdict::NotSent;
    }
    if live.deploy_id.is_some() {
        return Verdict::Unknown;
    }
    // Without a deploy id only the graph tells whose version it is, and only where the graph changed.
    let ours = pending.fingerprint.as_deref() == Some(live.fingerprint.as_str());
    let newer = pending.parent.is_none_or(|parent| live.version > parent);
    let changed = pending.parent.is_none()
        || before.is_some_and(|before| {
            before.engine_version == pending.parent
                && before
                    .fingerprint
                    .as_ref()
                    .is_some_and(|old| Some(old) != pending.fingerprint.as_ref())
        });
    if ours && newer && changed {
        Verdict::Deployed
    } else {
        Verdict::Unknown
    }
}

/// How a pipeline stands once it is settled.
#[derive(Debug)]
pub(crate) enum Standing {
    /// No deploy is open.
    Clear,
    /// The engine has this pending version; steps 4 and 5 are left.
    Open(Box<Version>),
    /// The engine's version is not the one deployed here.
    Diverged,
}

impl Pipelines {
    /// Settles `subject`, whose deploy lock the caller holds, and answers how it stands and the engine's live version.
    pub(crate) async fn settle(
        &self,
        deploys: &Deploys,
        subject: &Subject,
    ) -> Result<(Standing, Option<Deployed>), ApiError> {
        let live = deploys.engine.live(subject).await?;
        let mut tx = self
            .store
            .workspace(subject.org_id, subject.workspace_id)
            .await
            .map_err(store_error)?;
        let standing = settle_in(&mut tx, subject, live.as_ref()).await?;
        tx.commit().await.map_err(store_error)?;
        Ok((standing, live))
    }
}

async fn settle_in(
    tx: &mut TenantTx,
    subject: &Subject,
    live: Option<&Deployed>,
) -> Result<Standing, ApiError> {
    loop {
        if let Some(standing) = settle_once(tx, subject, live).await? {
            return Ok(standing);
        }
    }
}

/// One look at the versions, or `None` where it opened an earlier deploy again, which is to be judged next. The engine
/// had that one, so it is never opened a second time.
async fn settle_once(
    tx: &mut TenantTx,
    subject: &Subject,
    live: Option<&Deployed>,
) -> Result<Option<Standing>, ApiError> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {STANDING_COLUMNS} FROM pipeline_versions \
         WHERE pipeline_id = $1 AND state IN ('pending', 'live', 'diverged') ORDER BY number FOR UPDATE"
    )))
    .bind(subject.pipeline_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(sql_error)?;
    let rows = rows
        .iter()
        .map(Version::of)
        .collect::<Result<Vec<_>, _>>()?;
    let in_state = |state: &str| rows.iter().find(|version| version.state == state);
    let before = in_state("live");
    if let Some(pending) = in_state("pending") {
        match (verdict(pending, before, live), live) {
            (Verdict::NotSent, _) => {
                let reopened = end_failed(
                    tx,
                    pending.id,
                    &json!({
                        "class": DEPLOY_NOT_SENT,
                        "message": "The deploy ended before the engine had it.",
                    }),
                )
                .await?;
                if reopened {
                    return Ok(None);
                }
            }
            (Verdict::Deployed, Some(live)) => {
                let mut open = pending.clone();
                if open.step < 3 {
                    sent(tx, subject, open.id, live).await?;
                    open.step = 3;
                    open.engine_version = Some(live.version);
                }
                return Ok(Some(Standing::Open(Box::new(open))));
            }
            (Verdict::Deployed | Verdict::Unknown, _) => {
                diverge(tx, subject, live).await?;
                return Ok(Some(Standing::Diverged));
            }
        }
    }
    if let Some(before) = before
        && before.engine_version != live.map(|live| live.version)
    {
        diverge(tx, subject, live).await?;
        return Ok(Some(Standing::Diverged));
    }
    Ok(Some(if in_state("diverged").is_some() {
        Standing::Diverged
    } else {
        Standing::Clear
    }))
}

/// Writes step 3: the engine has the version as `live`.
pub(crate) async fn sent(
    tx: &mut TenantTx,
    subject: &Subject,
    version: Uuid,
    live: &Deployed,
) -> Result<(), ApiError> {
    sqlx::query(
        "UPDATE pipeline_versions SET deploy_step = 3, engine_version = $2 WHERE id = $1 AND state = 'pending'",
    )
    .bind(version)
    .bind(live.version.to_string())
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    sqlx::query("UPDATE pipelines SET engine_pipeline_id = $2 WHERE id = $1")
        .bind(subject.pipeline_id)
        .bind(live.engine_pipeline_id)
        .execute(&mut **tx)
        .await
        .map_err(sql_error)?;
    Ok(())
}

/// Ends the pending version `id` as failed, for `why`, and answers whether an earlier deploy is open again.
pub(crate) async fn end_failed(tx: &mut TenantTx, id: Uuid, why: &Value) -> Result<bool, ApiError> {
    sqlx::query(
        "UPDATE pipeline_versions SET state = 'failed', step_error = $2, deploy_ended_at = now() \
         WHERE id = $1 AND state = 'pending'",
    )
    .bind(id)
    .bind(why)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    reopen(tx, id).await
}

/// Opens the deploy again that `ended` superseded without replacing it in the engine, which still runs it: a person can
/// finish it. Answers whether there was one.
pub(crate) async fn reopen(tx: &mut TenantTx, ended: Uuid) -> Result<bool, ApiError> {
    let done = sqlx::query(
        "UPDATE pipeline_versions SET state = 'pending', deploy_ended_at = NULL WHERE id = ( \
           SELECT v.id FROM pipeline_versions e \
           JOIN pipeline_versions v ON v.pipeline_id = e.pipeline_id AND v.engine_version = e.parent_engine_version \
           WHERE e.id = $1 AND e.state IN ('failed', 'needs_decision') \
             AND v.state = 'superseded' AND v.deploy_step IN (3, 4) \
             AND NOT EXISTS (SELECT 1 FROM pipeline_versions l WHERE l.pipeline_id = e.pipeline_id \
               AND (l.state = 'pending' OR (l.state = 'live' AND l.engine_version = v.engine_version))) \
           ORDER BY v.number DESC LIMIT 1)",
    )
    .bind(ended)
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(done.rows_affected() == 1)
}

/// Marks what the platform took for the engine's version as not being it.
pub(crate) async fn diverge(
    tx: &mut TenantTx,
    subject: &Subject,
    live: Option<&Deployed>,
) -> Result<(), ApiError> {
    let message = live.map_or_else(
        || "The engine has no record of this pipeline: the record was lost.".to_owned(),
        |live| {
            format!(
                "The engine runs version {}, which was not deployed here.",
                live.version
            )
        },
    );
    sqlx::query(
        "UPDATE pipeline_versions SET state = 'diverged', step_error = $2, deploy_ended_at = now() \
         WHERE pipeline_id = $1 AND state IN ('pending', 'live')",
    )
    .bind(subject.pipeline_id)
    .bind(json!({ "class": VERSION_DIVERGED, "message": message }))
    .execute(&mut **tx)
    .await
    .map_err(sql_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEPLOY: Uuid = Uuid::from_u128(7);

    fn pending(step: i16, parent: Option<u64>) -> Version {
        Version {
            id: Uuid::from_u128(1),
            number: 2,
            state: "pending".to_owned(),
            step,
            deploy_id: Some(DEPLOY),
            parent,
            engine_version: None,
            fingerprint: Some("new".to_owned()),
            plan: None,
            decisions: BTreeMap::new(),
            deployed_by: None,
            owner: None,
            step_error: None,
        }
    }

    fn before(engine: u64, fingerprint: &str) -> Version {
        Version {
            state: "live".to_owned(),
            engine_version: Some(engine),
            fingerprint: Some(fingerprint.to_owned()),
            ..pending(5, None)
        }
    }

    fn live(version: u64, fingerprint: &str, deploy_id: Option<Uuid>) -> Deployed {
        Deployed {
            engine_pipeline_id: Uuid::from_u128(9),
            version,
            fingerprint: fingerprint.to_owned(),
            deploy_id,
        }
    }

    #[test]
    fn a_deploy_that_was_not_sent_is_not_deployed() {
        let old = before(4, "old");
        for step in [0, 1] {
            assert_eq!(
                verdict(
                    &pending(step, Some(4)),
                    Some(&old),
                    Some(&live(4, "old", None))
                ),
                Verdict::NotSent
            );
        }
        assert_eq!(
            verdict(
                &pending(2, Some(4)),
                Some(&old),
                Some(&live(4, "old", None))
            ),
            Verdict::NotSent
        );
        assert_eq!(verdict(&pending(2, None), None, None), Verdict::NotSent);
    }

    #[test]
    fn the_deploy_id_decides_where_the_engine_has_one() {
        let old = before(4, "new");
        assert_eq!(
            verdict(
                &pending(2, Some(4)),
                Some(&old),
                Some(&live(5, "new", Some(DEPLOY)))
            ),
            Verdict::Deployed
        );
        assert_eq!(
            verdict(
                &pending(2, Some(4)),
                Some(&old),
                Some(&live(5, "new", Some(Uuid::from_u128(8))))
            ),
            Verdict::Unknown
        );
    }

    #[test]
    fn without_a_deploy_id_only_a_changed_graph_is_ours() {
        let ask = pending(2, Some(4));
        let is = |old: Option<&Version>, engine| verdict(&ask, old, Some(&engine));
        assert_eq!(
            is(Some(&before(4, "old")), live(5, "new", None)),
            Verdict::Deployed
        );
        // Only options changed, so another's deploy of the old graph looks the same.
        assert_eq!(
            is(Some(&before(4, "new")), live(5, "new", None)),
            Verdict::Unknown
        );
        assert_eq!(
            is(Some(&before(4, "old")), live(5, "other", None)),
            Verdict::Unknown
        );
        assert_eq!(
            is(Some(&before(4, "old")), live(3, "new", None)),
            Verdict::Unknown
        );
        // The parent's graph is not known.
        assert_eq!(is(None, live(5, "new", None)), Verdict::Unknown);
        assert_eq!(
            verdict(&pending(2, None), None, Some(&live(1, "new", None))),
            Verdict::Deployed
        );
    }

    #[test]
    fn a_lost_record_and_a_later_version_are_unknown() {
        assert_eq!(
            verdict(&pending(2, Some(4)), Some(&before(4, "old")), None),
            Verdict::Unknown
        );
        let mut sent = pending(3, Some(4));
        sent.engine_version = Some(5);
        assert_eq!(
            verdict(&sent, None, Some(&live(5, "new", None))),
            Verdict::Deployed
        );
        assert_eq!(
            verdict(&sent, None, Some(&live(6, "new", None))),
            Verdict::Unknown
        );
        assert_eq!(verdict(&sent, None, None), Verdict::Unknown);
    }
}
