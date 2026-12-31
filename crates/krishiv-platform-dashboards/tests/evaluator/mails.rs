// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The emails of the alerts' events, with a mail server of the test's: who gets one and when, what is tried again and
//! how often, and that two copies of `platformd` send each once.

use std::collections::VecDeque;
use std::time::Duration;

use krishiv_platform_dashboards::alert_mails::{AlertMails, Delivery, MailOut};
use krishiv_platform_mail::Mail;
use krishiv_platform_store::queue::housekeeping::BoxFuture;

use super::*;

const UNREACHED: Delivery = Delivery::Failed {
    reason: "connect",
    again: true,
};

/// A mail server that keeps what it is handed. It takes everything unless `answers` says otherwise.
#[derive(Default)]
struct Out {
    handed: Mutex<Vec<(Uuid, Mail)>>,
    answers: Mutex<VecDeque<Delivery>>,
    /// Runs once, before the next email is answered.
    during: Mutex<Option<Hook>>,
}

impl std::fmt::Debug for Out {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Out")
    }
}

impl MailOut for Out {
    fn send<'a>(&'a self, org_id: Uuid, mail: &'a Mail) -> BoxFuture<'a, Delivery> {
        Box::pin(async move {
            let hook = self.during.lock().unwrap().take();
            if let Some(hook) = hook {
                hook.await;
            }
            self.handed.lock().unwrap().push((org_id, mail.clone()));
            let answer = self.answers.lock().unwrap().pop_front();
            answer.unwrap_or(Delivery::Sent)
        })
    }
}

impl Out {
    fn answer(&self, answers: impl IntoIterator<Item = Delivery>) {
        self.answers.lock().unwrap().extend(answers);
    }

    /// To whom and with which subject since the last call, sorted.
    fn taken(&self) -> Vec<(String, String)> {
        let mut taken: Vec<_> = std::mem::take(&mut *self.handed.lock().unwrap())
            .into_iter()
            .map(|(_, mail)| (mail.to, mail.subject))
            .collect();
        taken.sort();
        taken
    }
}

/// An email's change, state, reason and attempts.
type MailRow = (String, String, Option<String>, i32);

fn row(change: &str, state: &str, reason: Option<&str>, attempts: i32) -> MailRow {
    (
        change.to_owned(),
        state.to_owned(),
        reason.map(str::to_owned),
        attempts,
    )
}

fn to(person: &str, subject: &str) -> (String, String) {
    (format!("{person}@example.com"), subject.to_owned())
}

/// A workspace whose member ana makes the alerts, and the loop that sends their emails.
struct Mails {
    ws: Ws,
    out: Arc<Out>,
    mails: AlertMails,
}

impl Mails {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let ws = Ws::new().await?;
        let out = Arc::new(Out::default());
        let mails = AlertMails::new(
            ws.db.store.clone(),
            out.clone(),
            "https://console.example/",
            ws.metrics.clone(),
        );
        let it = Self { ws, out, mails };
        it.join(it.ws.ana).await;
        Ok(it)
    }

    /// Adds a person of the organization to the workspace.
    async fn join(&self, person: Uuid) {
        let mut tx = self.ws.tx().await;
        sqlx::query(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
        )
        .bind(self.ws.at.0)
        .bind(self.ws.at.1)
        .bind(person)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn leave(&self, person: Uuid) {
        self.ws
            .sql(
                "DELETE FROM workspace_members WHERE principal_id = $1",
                person,
            )
            .await;
    }

    /// A new person who is a member.
    async fn member(&self, name: &str) -> Uuid {
        let id = Uuid::new_v4();
        let mut tx = self.ws.db.store.organization(self.ws.at.0).await.unwrap();
        sqlx::query(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
             VALUES ($1, $2, 'person', $3, $3, $4, $4)",
        )
        .bind(self.ws.at.0)
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.com"))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        self.join(id).await;
        id
    }

    async fn write_to(&self, alert: Uuid, people: &[Uuid]) {
        let change = AlertChange {
            recipients: Some(people),
            ..AlertChange::default()
        };
        self.ws.change(alert, change).await;
    }

    /// Sends until nothing is due.
    async fn send(&self) {
        while self.mails.pass().await {}
    }

    /// Makes every waiting email due.
    async fn later(&self) {
        let mut tx = self.ws.tx().await;
        sqlx::query("UPDATE alert_mails SET next_at = now() WHERE state = 'pending'")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// The alert's emails, by event, then the opening first.
    async fn rows(&self, alert: Uuid) -> Vec<MailRow> {
        let mut tx = self.ws.tx().await;
        sqlx::query_as(
            "SELECT change, state, reason, attempts FROM alert_mails WHERE alert_id = $1 \
             ORDER BY event_id, change <> 'opened', state DESC, attempts",
        )
        .bind(alert)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    /// The minutes until the alert's waiting emails are due.
    async fn due_in(&self, alert: Uuid) -> Vec<i64> {
        let mut tx = self.ws.tx().await;
        sqlx::query_scalar(
            "SELECT round(extract(epoch FROM next_at - now()) / 60)::bigint FROM alert_mails \
             WHERE alert_id = $1 AND state = 'pending' ORDER BY change <> 'opened'",
        )
        .bind(alert)
        .fetch_all(&mut *tx)
        .await
        .unwrap()
    }

    fn count(&self, result: &str) -> Option<String> {
        self.ws
            .metric(&format!("alert_mails_total{{result=\"{result}\"}}"))
    }
}

#[tokio::test]
async fn an_email_says_that_an_alert_triggers_and_one_that_it_is_over() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(30))).await;
    m.send().await;
    assert!(m.out.taken().is_empty());

    m.ws.evaluate(id, rows(Some(-98_765))).await;
    m.send().await;
    let (org, mail) = m.out.handed.lock().unwrap()[0].clone();
    assert_eq!(org, m.ws.at.0);
    let page = format!(
        "https://console.example/w/{}/alerts/{}",
        m.ws.at.1,
        AlertId::from_uuid(id)
    );
    assert!(mail.text.contains(&page), "{}", mail.text);
    // What the alert observed is not in it.
    assert!(!format!("{mail:?}{}{}", mail.text, mail.html).contains("98765"));
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders triggered")]);

    // What changes nothing sends nothing: it still fires, fails, or has no data.
    for progress in [rows(Some(2)), failed("DIVIDE_BY_ZERO"), rows(None)] {
        m.ws.evaluate(id, progress).await;
        m.send().await;
        assert!(m.out.taken().is_empty());
    }
    m.ws.evaluate(id, rows(Some(30))).await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders is over")]);
    assert_eq!(
        m.rows(id).await,
        [
            row("opened", "sent", None, 1),
            row("resolved", "sent", None, 1)
        ]
    );
    assert_eq!(m.count("sent").as_deref(), Some("2"));
    Ok(())
}

#[tokio::test]
async fn a_refused_run_as_and_a_change_have_emails_of_their_own() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.answer(Answer::No);
    m.ws.pass().await;
    m.send().await;
    assert_eq!(
        m.out.taken(),
        [to("ana", "Alert few_orders is not checked")]
    );
    m.ws.answer(Answer::Yes);
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    assert_eq!(
        m.out.taken(),
        [
            to("ana", "Alert few_orders is checked again"),
            to("ana", "Alert few_orders triggered")
        ]
    );
    m.ws.change(id, OFF).await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders was changed")]);
    Ok(())
}

#[tokio::test]
async fn only_the_alerts_people_who_are_still_members_get_one() -> TestResult {
    let m = Mails::new().await?;
    let (ben, cy, di) = (
        m.member("ben").await,
        m.member("cy").await,
        m.member("di").await,
    );
    let id = m.ws.due("few_orders", &alert()).await;
    m.write_to(id, &[ben, cy, di]).await;
    m.leave(cy).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    // Off the alert between the event and the email.
    m.write_to(id, &[ben, di]).await;
    m.ws.sql(
        "UPDATE principals SET state = 'deactivated' WHERE id = $1",
        di,
    )
    .await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ben", "Alert few_orders triggered")]);
    let skipped = || row("opened", "skipped", Some("not_a_recipient"), 1);
    assert_eq!(
        m.rows(id).await,
        [skipped(), skipped(), row("opened", "sent", None, 1)]
    );

    // Whoever was not told that it opened is not told that it is over; nor is one added since.
    m.write_to(id, &[ben, m.ws.ana]).await;
    m.ws.evaluate(id, rows(Some(30))).await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ben", "Alert few_orders is over")]);
    // An alert that names nobody writes to nobody.
    m.write_to(id, &[]).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    assert!(m.out.taken().is_empty());
    assert_eq!(m.count("skipped").as_deref(), Some("2"));
    Ok(())
}

#[tokio::test]
async fn a_failed_email_is_tried_again_and_its_end_waits_for_it() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.out.answer([UNREACHED; 2]);
    m.send().await;
    assert_eq!(m.due_in(id).await, [1]);
    // It is over before anyone was told that it triggered: that waits as long.
    m.ws.evaluate(id, rows(Some(30))).await;
    assert_eq!(m.due_in(id).await, [1, 1]);
    m.out.taken();
    m.send().await;
    assert!(m.out.taken().is_empty());

    m.later().await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders triggered")]);
    assert_eq!(m.due_in(id).await, [5, 5]);
    m.later().await;
    m.send().await;
    let order: Vec<_> = std::mem::take(&mut *m.out.handed.lock().unwrap())
        .into_iter()
        .map(|(_, mail)| mail.subject)
        .collect();
    assert_eq!(
        order,
        ["Alert few_orders triggered", "Alert few_orders is over"]
    );
    assert_eq!(
        m.rows(id).await,
        [
            row("opened", "sent", None, 3),
            row("resolved", "sent", None, 1)
        ]
    );
    assert_eq!(m.count("retried").as_deref(), Some("2"));
    Ok(())
}

#[tokio::test]
async fn an_email_past_the_days_limit_waits_without_a_used_attempt() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    m.out.taken();
    // Told that it triggered, ana is also told that it is over, when the day's emails are not used up any more.
    m.ws.evaluate(id, rows(Some(30))).await;
    for _ in 0..7 {
        m.out.answer([Delivery::UsedUp]);
        m.later().await;
        m.send().await;
        assert_eq!(m.due_in(id).await, [60]);
    }
    assert_eq!(
        m.rows(id).await[1],
        row("resolved", "pending", Some("daily_limit"), 0)
    );
    m.out.taken();
    m.later().await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders is over")]);
    assert_eq!(m.rows(id).await[1], row("resolved", "sent", None, 1));

    // It does not wait longer than a day.
    m.ws.evaluate(id, rows(Some(3))).await;
    m.ws.sql(
        "UPDATE alert_mails SET created_at = now() - interval '25 hours' WHERE alert_id = $1 AND state = 'pending'",
        id,
    )
    .await;
    m.out.answer([Delivery::UsedUp]);
    m.send().await;
    assert_eq!(
        m.rows(id).await[2],
        row("opened", "failed", Some("daily_limit"), 1)
    );
    Ok(())
}

#[tokio::test]
async fn a_copy_waits_until_another_has_claimed() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    m.ws.evaluate(id, rows(Some(30))).await;
    m.out.taken();
    m.ws.evaluate(id, rows(Some(3))).await;
    // Another copy is about to claim: it holds the lock and no row.
    let mut tx = m.ws.tx().await;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('alert_mails:' || $1::text, 0))")
        .bind(m.ws.at.1)
        .execute(&mut *tx)
        .await?;
    let other = m.mails.clone();
    let pass = tokio::spawn(async move { other.pass().await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!pass.is_finished());
    // It claimed the closing. The copy that waited sees that, and does not send the newer opening beside it.
    m.ws.sql(
        "UPDATE alert_mails SET attempts = 1, lease = gen_random_uuid(), next_at = now() + interval '1 minute' \
         WHERE alert_id = $1 AND state = 'pending' AND change = 'resolved'",
        id,
    )
    .await;
    tx.commit().await?;
    assert!(!pass.await?);
    assert!(m.out.taken().is_empty());
    Ok(())
}

#[tokio::test]
async fn what_waits_about_an_older_event_is_skipped_when_the_alert_triggers_again() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    // The email that it is over is not taken, and the alert triggers again before it is tried again.
    m.ws.evaluate(id, rows(Some(30))).await;
    m.out.answer([UNREACHED]);
    m.send().await;
    m.out.taken();
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders triggered")]);
    m.later().await;
    m.send().await;
    assert!(m.out.taken().is_empty());
    assert_eq!(
        m.rows(id).await,
        [
            row("opened", "sent", None, 1),
            row("resolved", "skipped", Some("overtaken"), 1),
            row("opened", "sent", None, 1)
        ]
    );
    // The end of the newer event is told.
    m.ws.evaluate(id, rows(Some(30))).await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders is over")]);
    Ok(())
}

#[tokio::test]
async fn a_newer_opening_that_nobody_got_overtakes_nothing() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    m.ws.evaluate(id, rows(Some(30))).await;
    m.out.answer([UNREACHED]);
    m.send().await;
    // The alert triggers again, and the server refuses that email for good.
    m.ws.evaluate(id, rows(Some(3))).await;
    m.out.answer([Delivery::Failed {
        reason: "message_refused",
        again: false,
    }]);
    m.send().await;
    m.out.taken();
    m.later().await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders is over")]);
    assert_eq!(
        m.rows(id).await,
        [
            row("opened", "sent", None, 1),
            row("resolved", "sent", None, 2),
            row("opened", "failed", Some("message_refused"), 1)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn an_email_waits_while_one_of_an_older_event_is_sent() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.send().await;
    m.ws.evaluate(id, rows(Some(30))).await;
    // Another copy has claimed the closing and waits for the server.
    m.ws.sql(
        "UPDATE alert_mails SET attempts = 1, lease = gen_random_uuid(), next_at = now() + interval '1 minute' \
         WHERE alert_id = $1 AND state = 'pending'",
        id,
    )
    .await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.out.taken();
    m.send().await;
    assert!(m.out.taken().is_empty());
    // That copy is gone.
    m.later().await;
    m.send().await;
    assert_eq!(m.out.taken(), [to("ana", "Alert few_orders triggered")]);
    Ok(())
}

#[tokio::test]
async fn an_email_that_never_goes_out_ends_and_its_end_is_skipped() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.ws.evaluate(id, rows(Some(30))).await;
    m.out.answer([UNREACHED; 5]);
    for _ in 0..6 {
        m.later().await;
        m.send().await;
    }
    assert_eq!(m.out.taken().len(), 5);
    let not_opened = || row("resolved", "skipped", Some("not_opened"), 0);
    assert_eq!(
        m.rows(id).await,
        [row("opened", "failed", Some("connect"), 5), not_opened()]
    );
    assert_eq!(m.count("failed").as_deref(), Some("1"));

    // A refusal for good, and an organization without a mail server, are not tried again.
    for (answer, state, reason) in [
        (
            Delivery::Failed {
                reason: "recipient_refused",
                again: false,
            },
            "failed",
            "recipient_refused",
        ),
        (Delivery::NoServer, "skipped", "no_mail_server"),
    ] {
        let id = m.ws.due(reason, &alert()).await;
        m.ws.evaluate(id, rows(Some(3))).await;
        m.out.answer([answer]);
        m.send().await;
        assert_eq!(m.rows(id).await, [row("opened", state, Some(reason), 1)]);
    }
    Ok(())
}

#[tokio::test]
async fn two_copies_send_each_email_once() -> TestResult {
    let m = Mails::new().await?;
    let mut people = vec![m.ws.ana];
    for name in ["ben", "cy", "di", "ed", "flo"] {
        people.push(m.member(name).await);
    }
    let id = m.ws.due("few_orders", &alert()).await;
    m.write_to(id, &people).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    tokio::join!(m.send(), m.send());
    let told =
        ["ana", "ben", "cy", "di", "ed", "flo"].map(|name| to(name, "Alert few_orders triggered"));
    assert_eq!(m.out.taken(), told);
    Ok(())
}

#[tokio::test]
async fn a_copy_whose_claim_ended_writes_nothing() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    // While the first copy waits for the server, its claim ends and another copy sends the email.
    let (store, at, other) = (m.ws.db.store.clone(), m.ws.at, m.mails.clone());
    *m.out.during.lock().unwrap() = Some(Box::pin(async move {
        let mut tx = store.workspace(at.0, at.1).await.unwrap();
        sqlx::query("UPDATE alert_mails SET next_at = now()")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(other.pass().await);
    }));
    m.out.answer([Delivery::Sent, UNREACHED]);
    m.send().await;
    assert_eq!(m.out.taken().len(), 2);
    assert_eq!(m.rows(id).await, [row("opened", "sent", None, 2)]);
    assert_eq!(m.count("sent").as_deref(), Some("1"));
    assert_eq!(m.count("retried"), None);

    // One whose last attempt ended with its copy is not tried a sixth time.
    let id = m.ws.due("cut_off", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.ws.sql(
        "UPDATE alert_mails SET attempts = 5, lease = gen_random_uuid() WHERE alert_id = $1",
        id,
    )
    .await;
    m.send().await;
    assert!(m.out.taken().is_empty());
    assert_eq!(
        m.rows(id).await,
        [row("opened", "failed", Some("interrupted"), 5)]
    );
    Ok(())
}

#[tokio::test]
async fn a_stop_waits_for_the_email_under_way_and_begins_no_other() -> TestResult {
    let m = Mails::new().await?;
    let ben = m.member("ben").await;
    let id = m.ws.due("few_orders", &alert()).await;
    m.write_to(id, &[m.ws.ana, ben]).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    *m.out.during.lock().unwrap() = Some(Box::pin(async move {
        stop.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
    }));
    let run = m.mails.clone().run(async move { stopped.await.unwrap() });
    tokio::time::timeout(Duration::from_secs(30), run).await?;
    assert_eq!(m.out.taken().len(), 1);
    assert_eq!(
        m.rows(id).await,
        [
            row("opened", "sent", None, 1),
            row("opened", "pending", None, 0)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_deleted_alert_sends_nothing_more() -> TestResult {
    let m = Mails::new().await?;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.evaluate(id, rows(Some(3))).await;
    m.ws.delete(id).await;
    m.send().await;
    assert!(m.out.taken().is_empty());
    assert!(m.rows(id).await.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_change_of_the_people_keeps_the_evaluation_under_way() -> TestResult {
    let m = Mails::new().await?;
    let ben = m.member("ben").await;
    let id = m.ws.due("few_orders", &alert()).await;
    m.ws.pass().await;
    m.write_to(id, &[ben]).await;
    m.ws.progress(rows(Some(3)));
    m.ws.pass().await;
    assert!(m.ws.standing(id).await.is("triggered", true));
    m.send().await;
    assert_eq!(m.out.taken(), [to("ben", "Alert few_orders triggered")]);
    // Nor does it close what is open.
    m.write_to(id, &[ben, m.ws.ana]).await;
    assert_eq!(m.ws.events(id).await, [event("alert", true)]);
    m.send().await;
    assert!(m.out.taken().is_empty());
    Ok(())
}
