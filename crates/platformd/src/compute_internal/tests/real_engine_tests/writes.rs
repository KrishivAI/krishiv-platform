// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! WR1-b: writes end to end on a real engine, each through the statement path in a session that may write:
//! `INSERT OVERWRITE`, two writers of one table at once, and a commit over a storage quota. What the owner's grants
//! and the session's mode refuse is WR1-a's test in the parent module.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::Request;
use axum::http::Method;
use krishiv_platform_catalog::iceberg::commit::hooks::QuotaRoom;
use krishiv_platform_catalog::iceberg::commit::route::{CommitFacts, Commits, TableFiles};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::keys::TableKeys;
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_computes::statement_api::{EngineFailure, Progress};
use krishiv_platform_store::TenantTx;
use tokio::sync::Notify;
use uuid::Uuid;

use super::{LONG, Lab, Outcome, TestResult};
use crate::managed::ManagedCommits;

/// The next commit of a table stops before the catalog sees it, until the test lets it go.
#[derive(Default)]
pub(super) struct Hold {
    pub(super) reached: Notify,
    pub(super) go: Notify,
}

impl Hold {
    /// Says that the commit is here, and waits for the test.
    pub(super) async fn wait(&self) {
        self.reached.notify_one();
        self.go.notified().await;
    }
}

/// An outage of the catalog that begins right after it applied a commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Outage {
    /// The next commit is applied, its answer is lost, and the catalog is down from then on.
    AfterACommit,
    /// Every call about a table is answered with `503`.
    Down,
}

/// What a test changes in the catalog while the engine runs.
#[derive(Clone, Default)]
pub(super) struct Knobs {
    hold: Arc<Mutex<Option<Arc<Hold>>>>,
    /// The quota of every commit; the open edition has none.
    quota: Arc<Mutex<Option<QuotaRoom>>>,
    outage: Arc<Mutex<Option<Outage>>>,
}

impl Knobs {
    /// What the outage means for `request`; a commit starts one that waits for it.
    pub(super) fn outage(&self, request: &Request) -> Option<Outage> {
        if !request.uri().path().contains("/tables/") {
            return None;
        }
        let mut outage = self.outage.lock().unwrap_or_else(PoisonError::into_inner);
        match *outage {
            Some(Outage::AfterACommit) if request.method() != Method::POST => None,
            Some(Outage::AfterACommit) => outage.replace(Outage::Down),
            other => other,
        }
    }

    pub(super) fn set_outage(&self, outage: Option<Outage>) {
        *self.outage.lock().unwrap_or_else(PoisonError::into_inner) = outage;
    }

    /// `commits`, under this quota.
    pub(super) fn over(&self, commits: ManagedCommits) -> Quoted {
        Quoted {
            commits,
            quota: Arc::clone(&self.quota),
        }
    }

    /// The hold, when one is set and `request` commits to a table; it is spent.
    pub(super) fn taken(&self, request: &Request) -> Option<Arc<Hold>> {
        if request.method() != Method::POST || !request.uri().path().contains("/tables/") {
            return None;
        }
        self.hold
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    pub(super) fn hold(&self) -> Arc<Hold> {
        let hold = Arc::new(Hold::default());
        *self.hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&hold));
        hold
    }

    fn set_quota(&self, quota: Option<QuotaRoom>) {
        *self.quota.lock().unwrap_or_else(PoisonError::into_inner) = quota;
    }
}

/// The production commit path with a quota among its facts.
pub(super) struct Quoted {
    commits: ManagedCommits,
    quota: Arc<Mutex<Option<QuotaRoom>>>,
}

impl Commits for Quoted {
    fn recheck(&self, org_id: Uuid, by: &Committer) -> Arc<dyn Recheck> {
        self.commits.recheck(org_id, by)
    }

    fn facts<'a>(
        &'a self,
        conn: &'a mut TenantTx,
        by: &'a Committer,
        table: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        Box::pin(async move {
            let mut facts = self.commits.facts(conn, by, table).await?;
            let quota = self.quota.lock().unwrap_or_else(PoisonError::into_inner);
            facts.facts.quotas.extend(quota.clone());
            Ok(facts)
        })
    }

    fn files(&self, org_id: Uuid, by: &Committer, table: &TableRow) -> Arc<dyn TableFiles> {
        self.commits.files(org_id, by, table)
    }

    fn managed_root(&self, org_id: Uuid, workspace_id: Uuid) -> String {
        self.commits.managed_root(org_id, workspace_id)
    }

    fn keys(&self) -> Option<&dyn TableKeys> {
        self.commits.keys()
    }
}

/// A lab whose schema `lab.n` holds the empty table `t (a BIGINT)`, and ben, who may read and write it.
pub(super) async fn lab_with_a_writer() -> Result<(Lab, Uuid), Box<dyn Error>> {
    with_a_writer(Lab::new(&["lab"], false).await?).await
}

/// [`lab_with_a_writer`] in `lab`, which has the catalog `lab` and nothing in it.
pub(super) async fn with_a_writer(lab: Lab) -> Result<(Lab, Uuid), Box<dyn Error>> {
    lab.post("/namespaces", &serde_json::json!({"namespace": ["n"]}))
        .await?;
    lab.post(
        "/namespaces/n/tables",
        &serde_json::json!({"name": "t", "schema": {"type": "struct", "schema-id": 0, "fields": [
            {"id": 1, "name": "a", "required": false, "type": "long"}]}}),
    )
    .await?;
    let ben = lab.person("ben").await?;
    lab.grant(ben, "USE", "catalog", "lab").await?;
    lab.grant(ben, "USE", "schema", "n").await?;
    lab.grant(ben, "READ", "table", "t").await?;
    lab.grant(ben, "WRITE", "table", "t").await?;
    Ok((lab, ben))
}

/// Runs `text` as `who`, who may: it succeeds.
pub(super) async fn succeeds(lab: &Lab, who: Uuid, text: &str) -> TestResult {
    let end = lab.writing(who, text).await?;
    if matches!(end, Outcome::Ended(Progress::Succeeded { .. })) {
        return Ok(());
    }
    let said = match &end {
        Outcome::Refused(f) | Outcome::Ended(Progress::Failed(f)) => f.message.as_str(),
        Outcome::Ended(_) => "",
    };
    Err(format!("{text}: {end:?} {said}\n{}", lab.log()).into())
}

/// The failure `end` is.
pub(super) fn failure(end: Outcome) -> Result<EngineFailure, Box<dyn Error>> {
    match end {
        Outcome::Refused(f) | Outcome::Ended(Progress::Failed(f)) => Ok(f),
        other @ Outcome::Ended(_) => Err(format!("ran: {other:?}").into()),
    }
}

/// `lab.n.t` holds exactly `values`, read in a new session.
pub(super) async fn holds(lab: &Lab, who: Uuid, values: &[i64]) -> TestResult {
    let list: Vec<String> = values.iter().map(|v| format!("{v}L")).collect();
    let text = format!(
        "SELECT assert_true(sort_array(collect_list(a)) = array({})) FROM lab.n.t",
        list.join(", ")
    );
    succeeds(lab, who, &text).await
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn insert_overwrite_replaces_the_rows_of_a_table_its_owner_may_write() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    succeeds(&lab, ben, "INSERT INTO lab.n.t VALUES (1), (2)").await?;
    holds(&lab, ben, &[1, 2]).await?;
    // The new rows come from the table itself: read before they are replaced.
    succeeds(
        &lab,
        ben,
        "INSERT OVERWRITE lab.n.t SELECT a + 10 FROM lab.n.t WHERE a > 1",
    )
    .await?;
    holds(&lab, ben, &[12]).await?;

    let eve = lab.person("eve").await?;
    lab.grant(eve, "USE", "catalog", "lab").await?;
    lab.grant(eve, "USE", "schema", "n").await?;
    lab.grant(eve, "READ", "table", "t").await?;
    let f = failure(
        lab.writing(eve, "INSERT OVERWRITE lab.n.t VALUES (0)")
            .await?,
    )?;
    assert!(f.message.contains("403"), "{f:?} {}", f.message);
    holds(&lab, eve, &[12]).await
}

/// The first writer's commit is held while the second commits, so its base is old when the catalog sees it.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn two_writers_of_one_table_end_as_if_one_ran_after_the_other() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    let race = async |first: &str, second: &str| -> Result<Outcome, Box<dyn Error>> {
        let hold = lab.knobs.hold();
        let late = async { tokio::time::timeout(LONG * 2, lab.writing(ben, first)).await? };
        let winner = async {
            tokio::time::timeout(LONG, hold.reached.notified()).await?;
            let won = succeeds(&lab, lab.asha, second).await;
            hold.go.notify_one();
            won
        };
        let (late, won) = tokio::join!(late, winner);
        won?;
        late
    };
    let conflicts = || {
        let refusals = lab.refusals.lock().unwrap_or_else(PoisonError::into_inner);
        refusals
            .iter()
            .filter(|r| r.contains("CommitFailedException"))
            .count()
    };

    // An append is made again on the new base: both rows are there.
    let end = race(
        "INSERT INTO lab.n.t VALUES (1)",
        "INSERT INTO lab.n.t VALUES (2)",
    )
    .await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        lab.log()
    );
    assert_eq!(conflicts(), 1, "the catalog refused the old base once");
    holds(&lab, ben, &[1, 2]).await?;

    // An overwrite is made again too, over the row it never saw: Iceberg's rule when a write names no isolation level,
    // and the same as the overwrite running second.
    let end = race(
        "INSERT OVERWRITE lab.n.t VALUES (9)",
        "INSERT INTO lab.n.t VALUES (3)",
    )
    .await?;
    assert!(
        matches!(end, Outcome::Ended(Progress::Succeeded { .. })),
        "{end:?}\n{}",
        lab.log()
    );
    assert_eq!(conflicts(), 2, "the catalog refused the old base once more");
    holds(&lab, ben, &[9]).await
}

#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_commit_over_the_quota_fails_the_statement_and_changes_nothing() -> TestResult {
    let (lab, ben) = lab_with_a_writer().await?;
    succeeds(&lab, ben, "INSERT INTO lab.n.t VALUES (1)").await?;
    lab.knobs.set_quota(Some(QuotaRoom {
        scope: "workspace",
        used: 100,
        limit: 101,
    }));
    for text in [
        "INSERT INTO lab.n.t VALUES (2)",
        "INSERT INTO lab.n.t SELECT * FROM range(1000)",
    ] {
        let f = failure(lab.writing(ben, text).await?)?;
        // The engine keeps the catalog's reason (`quota_exceeded`, below) in its log: the message has the status only.
        assert_eq!(f.class, "KRISHIV_ICEBERG_COMMIT_FAILED", "{text}");
        assert!(f.message.contains("403"), "{text}: {}", f.message);
    }
    let refused = lab
        .refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert!(
        refused.len() == 2 && refused.iter().all(|r| r.contains("quota_exceeded")),
        "each statement asks once: {refused:?}"
    );
    holds(&lab, ben, &[1]).await?;

    lab.knobs.set_quota(None);
    succeeds(&lab, ben, "INSERT INTO lab.n.t VALUES (2)").await?;
    holds(&lab, ben, &[1, 2]).await
}
