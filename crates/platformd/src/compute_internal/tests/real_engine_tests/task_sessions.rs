// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! JB1-6b: the engine sessions of a job's SQL task on a real engine, over the platform's own catalog. Each test counts
//! the rows of the target table: a statement takes effect at most once, whatever is cut, killed or closed meanwhile,
//! and its answer is definite only when that is certain.

use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use krishiv_platform_api::task_session::{
    EngineAnswer, OpenAnswer, TaskSession, TaskSessions as _, TaskStatement,
};
use krishiv_platform_computes::statement_api::{
    ConnectEngine, ConnectSessions, NOT_BY_NAME, RUN_AS_NOT_ALLOWED,
};
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_identity::authority::ROLE_STATEMENTS;
use krishiv_platform_types::clock::SystemClock;
use tokio::sync::Notify;
use uuid::Uuid;

use super::writes::{Hold, Outage, holds, lab_with_a_writer};
use crate::statement_access::DecisionStatements;

use super::{LONG, Lab, MEMBER, TestResult, start};

const INSERT: &str = "INSERT INTO lab.n.t VALUES (1)";
/// Long enough for what an engine still had under way to reach the table.
const SETTLE: Duration = Duration::from_secs(3);

/// A lab with one running attempt of a job that acts as ben, who has no other open statement.
pub(super) struct Task {
    pub(super) lab: Lab,
    pub(super) sessions: ConnectSessions,
    pub(super) session: TaskSession,
    /// Cuts every connection to the member.
    cut: Arc<Notify>,
}

/// Passes each connection on to `to`, until `cut`.
async fn proxy(to: SocketAddr, cut: Arc<Notify>) -> Result<SocketAddr, Box<dyn Error>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut near, _)) = listener.accept().await {
            let cut = Arc::clone(&cut);
            tokio::spawn(async move {
                let Ok(mut far) = tokio::net::TcpStream::connect(to).await else {
                    return;
                };
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut near, &mut far) => {}
                    () = cut.notified() => {}
                }
            });
        }
    });
    Ok(address)
}

impl Task {
    pub(super) async fn new() -> Result<Self, Box<dyn Error>> {
        let (lab, ben) = lab_with_a_writer().await?;
        let cut = Arc::new(Notify::new());
        let address = proxy(lab.server.address, Arc::clone(&cut)).await?;
        let run = Uuid::new_v4();
        let mut tx = lab.db.store.workspace(lab.org, lab.ws).await?;
        sqlx::query(
            "UPDATE console_statements SET state = 'succeeded', finished_at = now() WHERE owner_principal = $1",
        )
        .bind(ben)
        .execute(&mut *tx)
        .await?;
        let (compute, name): (Uuid, String) =
            sqlx::query_as("UPDATE computes SET desired_state = 'running' RETURNING id, name")
                .fetch_one(&mut *tx)
                .await?;
        sqlx::query(
            "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
             accepts_new, address) VALUES ($1, $2, $3, $4, 'small', 'running', 'start', true, $5)",
        )
        .bind(lab.org)
        .bind(lab.ws)
        .bind(lab.member)
        .bind(compute)
        .bind(address.to_string())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO runs (org_id, workspace_id, id, job_id, job_name, job_version_id, state, trigger_kind, \
             run_as_principal) VALUES ($1, $2, $3, $3, 'j', $3, 'running', 'manual', $4)",
        )
        .bind(lab.org)
        .bind(lab.ws)
        .bind(run)
        .bind(ben)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO task_attempts (org_id, workspace_id, run_id, task_key, repair_pass, attempt, state, \
             task_kind, job_version_id) VALUES ($1, $2, $3, 't', 0, 1, 'running', 'sql', $3)",
        )
        .bind(lab.org)
        .bind(lab.ws)
        .bind(run)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        lab.grant(ben, "RUN", "compute", &name).await?;

        let program = lab
            .authority
            .issue_program(ROLE_STATEMENTS, SystemTime::now())?;
        let tls = TlsMaterial {
            ca_pem: lab.authority.root_pem().to_owned(),
            cert_pem: program.chain_pem.clone(),
            key_pem: program.key_pem.clone(),
            domain: MEMBER.to_owned(),
        };
        let engine = ConnectEngine::new(Arc::new(move |_| Ok(tls.clone())), Duration::from_secs(1));
        let access = DecisionStatements::new(lab.db.store.clone(), Arc::new(SystemClock));
        let mut task = Self {
            sessions: ConnectSessions::new(lab.db.store.clone(), engine, Arc::new(access)),
            session: TaskSession {
                org_id: lab.org,
                workspace_id: lab.ws,
                compute_id: compute,
                session_id: Uuid::now_v7(),
                engine: None,
                run_as: ben,
                tags: BTreeMap::from([("job_id", "j".to_owned())]),
            },
            lab,
            cut,
        };
        task.open().await?;
        Ok(task)
    }

    /// Opens the session and stores what the engine calls it, as the executor does.
    pub(super) async fn open(&mut self) -> TestResult {
        let engine = match self.sessions.open(&self.session).await {
            OpenAnswer::Open(engine) => engine,
            other => return Err(format!("{other:?}\n{}", self.lab.log()).into()),
        };
        let mut tx = self
            .lab
            .db
            .store
            .workspace(self.lab.org, self.lab.ws)
            .await?;
        sqlx::query(
            "UPDATE task_attempts SET engine_session_id = $1, engine_server_session_id = $2, \
             engine_member_id = $3",
        )
        .bind(self.session.session_id)
        .bind(&engine.server_id)
        .bind(engine.member_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.session.engine = Some(engine);
        Ok(())
    }

    /// The attempt is over, and its session is not confirmed closed.
    pub(super) async fn end_attempt(&self) -> TestResult {
        let mut tx = self
            .lab
            .db
            .store
            .workspace(self.lab.org, self.lab.ws)
            .await?;
        sqlx::query("UPDATE task_attempts SET state = 'failed', ended_at = now()")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Kills the engine and starts it again as the same member, with `extra` settings.
    pub(super) async fn restart(&mut self, extra: &[(&str, &str)]) -> TestResult {
        self.lab.server.child.kill()?;
        tokio::time::timeout(LONG, async {
            while self.lab.server.child.try_wait()?.is_none() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Ok::<_, std::io::Error>(())
        })
        .await??;
        let dir = self.lab.base.0.join(format!("engine-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        let settings = self
            .lab
            .settings
            .iter()
            .cloned()
            .chain(extra.iter().map(|&(k, v)| (k.to_owned(), v.to_owned())))
            .collect();
        self.lab.server = start(&self.lab.authority, &dir, settings, &self.lab.token).await?;
        let address = proxy(self.lab.server.address, Arc::clone(&self.cut)).await?;
        let mut tx = self
            .lab
            .db
            .store
            .workspace(self.lab.org, self.lab.ws)
            .await?;
        sqlx::query("UPDATE compute_members SET address = $1")
            .bind(address.to_string())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn run(&self, id: &str, sql: &str, follow: bool) -> Result<EngineAnswer, Box<dyn Error>> {
        self.run_with(id, sql, follow, &BTreeMap::new()).await
    }

    async fn run_with(
        &self,
        id: &str,
        sql: &str,
        follow: bool,
        parameters: &BTreeMap<String, String>,
    ) -> Result<EngineAnswer, Box<dyn Error>> {
        let statement = TaskStatement {
            query_id: id,
            sql,
            parameters,
            follow,
            capture: None,
        };
        Ok(tokio::time::timeout(LONG, self.sessions.run(&self.session, statement)).await?)
    }

    /// `sql` succeeds under a query id of its own.
    async fn done(&self, sql: &str) -> TestResult {
        let answer = self.run(&id(), sql, false).await?;
        if answer == EngineAnswer::Done {
            return Ok(());
        }
        Err(format!("{sql}: {answer:?}\n{}", self.lab.log()).into())
    }

    /// Sends [`INSERT`] as `id` and does `then` while its commit waits in front of the catalog. The commit goes on after
    /// `then`, and the answer is what the sender got.
    async fn held<F>(&self, id: &str, then: F) -> Result<EngineAnswer, Box<dyn Error>>
    where
        F: AsyncFnOnce() -> TestResult,
    {
        let hold: Arc<Hold> = self.lab.knobs.hold();
        let meanwhile = async {
            tokio::time::timeout(LONG, hold.reached.notified()).await?;
            let done = then().await;
            hold.go.notify_one();
            done
        };
        let (answer, done) = tokio::join!(self.run(id, INSERT, false), meanwhile);
        done?;
        answer
    }

    /// The table's rows, once nothing is under way any more.
    async fn holds(&self, values: &[i64]) -> TestResult {
        tokio::time::sleep(SETTLE).await;
        holds(&self.lab, self.lab.asha, values).await
    }

    /// The statement `id` is not known to have failed: its answer is [`EngineAnswer::Done`] with one row in the table,
    /// or in doubt with at most one.
    async fn at_most_once(&self, answer: &EngineAnswer) -> TestResult {
        match answer {
            EngineAnswer::Done => self.holds(&[1]).await,
            EngineAnswer::OutcomeUnknown { .. } | EngineAnswer::SessionNotOpen => {
                match self.holds(&[]).await {
                    Ok(()) => Ok(()),
                    Err(_) => self.holds(&[1]).await,
                }
            }
            other => Err(format!("{other:?}\n{}", self.lab.log()).into()),
        }
    }
}

/// A query id.
fn id() -> String {
    Uuid::now_v7().to_string()
}

fn class(answer: &EngineAnswer) -> &str {
    match answer {
        EngineAnswer::Failed { class, .. } => class,
        _ => "",
    }
}

/// A person who was deactivated after the run was placed gets no session for its next attempt.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_deactivated_run_as_identity_gets_no_further_session() -> TestResult {
    let mut task = Task::new().await?;
    task.done(INSERT).await?;
    let mut tx = task.lab.db.store.organization(task.lab.org).await?;
    sqlx::query("UPDATE principals SET state = 'deactivated' WHERE id = $1")
        .bind(task.session.run_as)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    task.session.session_id = Uuid::now_v7();
    task.session.engine = None;
    match task.sessions.open(&task.session).await {
        OpenAnswer::Failed { class, .. } => assert_eq!(class, RUN_AS_NOT_ALLOWED),
        other => return Err(format!("{other:?}").into()),
    }
    Ok(())
}

/// Tests 9 and 15: the statements of one session, as the run's principal, whose only open work is the attempt.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_tasks_statements_run_in_one_session_with_its_principals_grants() -> TestResult {
    let task = Task::new().await?;
    task.done(INSERT).await?;
    let day = BTreeMap::from([("day".to_owned(), "7".to_owned())]);
    let bound = "INSERT INTO lab.n.t SELECT CAST(:day AS BIGINT)";
    assert_eq!(
        task.run_with(&id(), bound, false, &day).await?,
        EngineAnswer::Done
    );
    task.holds(&[1, 7]).await?;

    // A query: another copy that follows it gets its end, and an error while its rows are computed is definite.
    let query = id();
    let count = "SELECT count(*) FROM lab.n.t";
    for follow in [false, true] {
        assert_eq!(
            task.run(&query, count, follow).await?,
            EngineAnswer::Done,
            "follow {follow}\n{}",
            task.lab.log()
        );
    }
    let zero = task
        .run(&id(), "SELECT 1 / (a - 1) FROM lab.n.t", false)
        .await?;
    assert_eq!(class(&zero), "DIVIDE_BY_ZERO", "{zero:?}");
    let raised = task
        .run(&id(), "SELECT raise_error('no') FROM lab.n.t", false)
        .await?;
    assert!(matches!(raised, EngineAnswer::Failed { .. }), "{raised:?}");

    // Parse and analysis errors are definite; the session goes on after each.
    for (sql, expected) in [
        ("INSERT INTO lab.n.t VALUES (((", "PARSE_SYNTAX_ERROR"),
        (
            "INSERT INTO lab.n.t SELECT b FROM lab.n.t",
            "UNRESOLVED_COLUMN",
        ),
        ("SET spark.sql.shuffle.partitions = 3", NOT_BY_NAME),
        ("CREATE TEMPORARY VIEW v AS SELECT 1", NOT_BY_NAME),
    ] {
        let answer = task.run(&id(), sql, false).await?;
        assert!(class(&answer).starts_with(expected), "{sql}: {answer:?}");
    }
    // Test 10d: an error while an insert computes its rows is not listed, so nothing is promised.
    let answer = task
        .run(
            &id(),
            "INSERT INTO lab.n.t SELECT 1 DIV (a - 1) FROM lab.n.t",
            false,
        )
        .await?;
    assert!(
        matches!(answer, EngineAnswer::OutcomeUnknown { .. }),
        "{answer:?}"
    );
    task.holds(&[1, 7]).await
}

/// Tests 1 and 4: the copy that sent the insert stops while its commit is under way; the next copy only follows it.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_copy_that_stops_leaves_at_most_one_insert() -> TestResult {
    let task = Task::new().await?;
    let insert = id();
    let hold = task.lab.knobs.hold();
    tokio::select! {
        answer = task.run(&insert, INSERT, false) => return Err(format!("ended: {answer:?}").into()),
        reached = tokio::time::timeout(LONG, hold.reached.notified()) => reached?,
    }
    hold.go.notify_one();
    let answer = task.run(&insert, INSERT, true).await?;
    task.at_most_once(&answer).await?;
    // A statement the engine never saw is not started by one who follows it.
    let answer = task
        .run(&id(), "INSERT INTO lab.n.t VALUES (5)", true)
        .await?;
    assert!(
        matches!(answer, EngineAnswer::OutcomeUnknown { .. }),
        "{answer:?}"
    );
    task.done("SELECT assert_true(count_if(a = 5) = 0) FROM lab.n.t")
        .await
}

/// Test 5: every connection to the member is cut while the commit is under way.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_cut_connection_leaves_at_most_one_insert() -> TestResult {
    let task = Task::new().await?;
    let answer = task
        .held(&id(), async || {
            task.cut.notify_waiters();
            Ok(())
        })
        .await?;
    task.at_most_once(&answer).await
}

/// Test 2: the engine is killed while the insert runs, and started again as the same member.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_killed_engine_leaves_at_most_one_insert_and_takes_no_statement_of_the_old_session()
-> TestResult {
    let mut task = Task::new().await?;
    let insert = id();
    let hold = task.lab.knobs.hold();
    tokio::select! {
        answer = task.run(&insert, INSERT, false) => return Err(format!("ended: {answer:?}").into()),
        reached = tokio::time::timeout(LONG, hold.reached.notified()) => reached?,
    }
    task.restart(&[]).await?;
    hold.go.notify_one();
    let answer = task.run(&insert, INSERT, true).await?;
    assert_eq!(answer, EngineAnswer::SessionNotOpen);
    task.at_most_once(&answer).await?;
    let late = task
        .run(&id(), "INSERT INTO lab.n.t VALUES (2)", false)
        .await?;
    assert_eq!(late, EngineAnswer::SessionNotOpen);
    task.at_most_once(&answer).await?;
    assert!(
        task.sessions.close(&task.session).await,
        "the new engine refuses the old id, which confirms the close"
    );
    Ok(())
}

/// Tests 3 and 8: after a close a statement that names the session is refused, also when the engine has forgotten
/// that it closed it.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_closed_session_takes_no_statement_also_when_the_engine_forgot_it() -> TestResult {
    let mut task = Task::new().await?;
    task.restart(&[("krishiv.connect.session.closedTombstones", "1")])
        .await?;
    task.session.session_id = Uuid::now_v7();
    task.open().await?;
    assert!(task.sessions.close(&task.session).await);
    let late = task.run(&id(), INSERT, false).await?;
    assert_eq!(late, EngineAnswer::SessionNotOpen);

    let mut other = task.session.clone();
    (other.session_id, other.engine) = (Uuid::now_v7(), None);
    let OpenAnswer::Open(engine) = task.sessions.open(&other).await else {
        return Err("the second session did not open".into());
    };
    other.engine = Some(engine);
    assert!(task.sessions.close(&other).await);
    let late = task.run(&id(), INSERT, false).await?;
    assert_eq!(late, EngineAnswer::SessionNotOpen);
    assert!(task.sessions.close(&task.session).await, "closed again");
    task.holds(&[]).await
}

/// Test 6: the attempt ends and its session is closed while the commit is on its way. The catalog refuses what comes
/// for an attempt that is over, while its principal has nothing else open on the member.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_commit_that_arrives_after_its_attempt_ended_changes_nothing() -> TestResult {
    let task = Task::new().await?;
    let answer = task
        .held(&id(), async || {
            task.end_attempt().await?;
            let _ = task.sessions.close(&task.session).await;
            Ok(())
        })
        .await?;
    assert!(
        !matches!(answer, EngineAnswer::Done | EngineAnswer::Failed { .. }),
        "{answer:?}"
    );
    task.holds(&[]).await
}

/// Test 10c: the catalog applies the commit and is down from then on, so the engine cannot learn it.
#[tokio::test]
#[ignore = "needs a krishiv binary of 0.4.0 or later (KRISHIV_PLATFORM_TEST_ENGINE)"]
async fn a_commit_whose_answer_is_lost_is_never_a_definite_failure() -> TestResult {
    let task = Task::new().await?;
    task.lab.knobs.set_outage(Some(Outage::AfterACommit));
    let answer = task.run(&id(), INSERT, false).await?;
    task.lab.knobs.set_outage(None);
    assert!(
        matches!(answer, EngineAnswer::OutcomeUnknown { .. }),
        "{answer:?}"
    );
    task.holds(&[1]).await
}
