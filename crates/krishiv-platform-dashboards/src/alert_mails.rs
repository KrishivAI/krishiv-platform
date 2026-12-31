// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The emails of the alerts' events (table `alert_mails`): one to each of the alert's people when an event opens, and
//! one when it closes to those who were told that it opened. An evaluation that changes nothing sends nothing.
//!
//! The rows are written in the transaction that opens or closes the event (`opened`, `closed`), so an email is
//! never of an event that did not happen. [`AlertMails`] sends them afterwards: each copy of `platformd` runs it, and
//! an email belongs to the copy that claimed it until the claim ends. An email is sent **at least once**: a copy that
//! stops between the mail server's answer and the row's write sends it again.
//!
//! The last email that a person gets of an alert is never of an older event than one before it: when an alert triggers
//! again, what is still waiting about the time before is skipped.
//!
//! Who may get it is asked again before each email. It has the alert's name, what happened and a link, and never what
//! the alert observed, its query or its data: those come from what its run-as principal may read.

mod letter;
mod rows;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use krishiv_platform_api::store_cause;
use krishiv_platform_mail::Mail;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_telemetry::metrics::Metrics;
use tokio::task::JoinSet;
use uuid::Uuid;

use rows::{Outcome, Taken};
pub(crate) use rows::{closed, opened};

/// The pause between two looks for due emails.
const POLL: Duration = Duration::from_secs(10);
/// The workspaces that a pass sends for at a time.
const WORKSPACES: i64 = 8;
/// Those of one organization among them.
const OF_AN_ORGANIZATION: i64 = 2;
/// The emails that a pass takes of a workspace, sent one after the other.
const OF_A_WORKSPACE: i64 = 4;
/// How long a claim lasts. The emails of one claim have to end well before it does.
const LEASE: Duration = Duration::from_mins(2);
/// The most time for one email.
const SEND_TIME: Duration = Duration::from_secs(20);
const _: () = assert!(SEND_TIME.as_secs() * OF_A_WORKSPACE.unsigned_abs() < LEASE.as_secs());
/// The pauses after a failed attempt; the attempt after the last pause is the last one.
const PAUSES: [Duration; 4] = [
    Duration::from_mins(1),
    Duration::from_mins(5),
    Duration::from_mins(15),
    Duration::from_mins(60),
];
/// The most attempts of an email.
const ATTEMPTS: i32 = 5;
/// The pause of an email that finds the day's emails used up. It is not an attempt; the email waits so for at most a day
/// ([`Taken::old`]), and the count starts again within it.
const NEXT_DAY: Duration = Duration::from_hours(1);

/// What came of handing an email to the organization's mail server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// The server took it.
    Sent,
    /// The organization has no mail server.
    NoServer,
    /// The organization's emails of the day are used up; the server was not asked.
    UsedUp,
    /// It was not taken.
    Failed {
        /// Why, in a word of the platform's.
        reason: &'static str,
        /// Whether another attempt may help.
        again: bool,
    },
}

/// Sends an organization's emails.
pub trait MailOut: Send + Sync + fmt::Debug {
    /// Hands `mail` to the mail server of the organization `org_id`.
    fn send<'a>(&'a self, org_id: Uuid, mail: &'a Mail) -> BoxFuture<'a, Delivery>;
}

/// The loop that sends the emails.
#[derive(Clone)]
pub struct AlertMails {
    store: Store,
    out: Arc<dyn MailOut>,
    console_url: Arc<str>,
    metrics: Arc<Metrics>,
}

impl fmt::Debug for AlertMails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AlertMails").finish_non_exhaustive()
    }
}

impl AlertMails {
    /// The loop over `store`, which sends through `out`; the links begin with the console's origin.
    #[must_use]
    pub fn new(
        store: Store,
        out: Arc<dyn MailOut>,
        console_url: &str,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self {
            store,
            out,
            console_url: console_url.trim_end_matches('/').into(),
            metrics,
        }
    }

    /// Runs until `stop` ends, and then until the emails that are being sent have ended: one that is cut off after the
    /// server took it would be sent twice.
    pub async fn run(self, stop: impl Future<Output = ()> + Send) {
        let stopping = Arc::new(AtomicBool::new(false));
        tokio::pin!(stop);
        loop {
            let again = {
                let pass = self.pass_until(&stopping);
                tokio::pin!(pass);
                tokio::select! {
                    again = &mut pass => again,
                    () = &mut stop => {
                        stopping.store(true, Ordering::Relaxed);
                        pass.await;
                        return;
                    }
                }
            };
            let pause = if again { Duration::ZERO } else { POLL };
            tokio::select! {
                () = &mut stop => return,
                () = tokio::time::sleep(pause) => {}
            }
        }
    }

    /// Sends what is due, a few emails of a few workspaces, and answers whether there may be more.
    pub async fn pass(&self) -> bool {
        self.pass_until(&Arc::new(AtomicBool::new(false))).await
    }

    /// As [`Self::pass`]; once `stopping` is set no further email is begun.
    async fn pass_until(&self, stopping: &Arc<AtomicBool>) -> bool {
        let due = match self.due().await {
            Ok(due) => due,
            Err(error) => {
                tracing::warn!(cause = %store_cause(&error), "the alerts' emails were not looked for");
                return false;
            }
        };
        let mut running = JoinSet::new();
        for at in due {
            let (mails, stopping) = (self.clone(), Arc::clone(stopping));
            running.spawn(async move {
                mails.of_workspace(at, &stopping).await.unwrap_or_else(|error| {
                    tracing::warn!(cause = %store_cause(&error), "a workspace's alert emails were not sent");
                    // With the database away, the next look waits.
                    false
                })
            });
        }
        let mut again = false;
        while let Some(ended) = running.join_next().await {
            match ended {
                Ok(taken) => again |= taken,
                Err(_) => tracing::warn!("the sending of a workspace's alert emails ended early"),
            }
        }
        again
    }

    async fn due(&self) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let due = rows::due_workspaces(&mut tx, WORKSPACES, OF_AN_ORGANIZATION).await?;
        tx.commit().await?;
        Ok(due)
    }

    /// Claims the workspace's due emails and sends them; whether there were any.
    async fn of_workspace(
        &self,
        at: (Uuid, Uuid),
        stopping: &AtomicBool,
    ) -> Result<bool, StoreError> {
        let lease = Uuid::now_v7();
        let mut tx = self.store.workspace(at.0, at.1).await?;
        rows::one_copy(&mut tx, at.1).await?;
        let (skipped, failed) = rows::settle(&mut tx, at, ATTEMPTS).await?;
        let taken = rows::claim(&mut tx, at, lease, LEASE, OF_A_WORKSPACE).await?;
        tx.commit().await?;
        self.metrics.alert_mails("skipped", skipped);
        self.metrics.alert_mails("failed", failed);
        for mail in &taken {
            if stopping.load(Ordering::Relaxed) {
                let mut tx = self.store.workspace(at.0, at.1).await?;
                rows::release(&mut tx, at, lease).await?;
                tx.commit().await?;
                break;
            }
            let outcome = self.deliver(at, mail).await?;
            let mut tx = self.store.workspace(at.0, at.1).await?;
            let kept = rows::end(&mut tx, at, mail, lease, outcome).await?;
            tx.commit().await?;
            if kept {
                self.metrics.alert_mails(outcome.word(), 1);
            }
        }
        Ok(!taken.is_empty())
    }

    /// Sends one email, if the person may still get it. No transaction is open while the mail server is asked.
    async fn deliver(&self, at: (Uuid, Uuid), mail: &Taken) -> Result<Outcome, StoreError> {
        let mut tx = self.store.workspace(at.0, at.1).await?;
        let facts = rows::facts(&mut tx, at, mail).await?;
        tx.commit().await?;
        let Some(facts) = facts else {
            return Ok(Outcome::Skipped("not_a_recipient"));
        };
        let letter = letter::letter(&facts, mail, &self.console_url);
        let delivery = tokio::time::timeout(SEND_TIME, self.out.send(at.0, &letter))
            .await
            .unwrap_or(Delivery::Failed {
                reason: "timeout",
                again: true,
            });
        Ok(outcome(delivery, mail.attempts, mail.old))
    }
}

/// What an email's row says after its attempt number `attempts`; `old` is [`Taken::old`].
fn outcome(delivery: Delivery, attempts: i32, old: bool) -> Outcome {
    match delivery {
        Delivery::Sent => Outcome::Sent,
        Delivery::NoServer => Outcome::Skipped("no_mail_server"),
        Delivery::UsedUp if old => Outcome::Failed("daily_limit"),
        Delivery::UsedUp => Outcome::Waits("daily_limit", NEXT_DAY),
        Delivery::Failed { reason, again } => {
            let pause = usize::try_from(attempts - 1)
                .ok()
                .and_then(|n| PAUSES.get(n));
            match pause {
                Some(pause) if again => Outcome::Again(reason, *pause),
                _ => Outcome::Failed(reason),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_email_is_tried_five_times_with_longer_pauses() {
        let failed = |again| Delivery::Failed {
            reason: "connect",
            again,
        };
        for (attempts, minutes) in [(1, 1), (2, 5), (3, 15), (4, 60)] {
            assert_eq!(
                outcome(failed(true), attempts, true),
                Outcome::Again("connect", Duration::from_mins(minutes))
            );
        }
        assert_eq!(
            outcome(failed(true), ATTEMPTS, false),
            Outcome::Failed("connect")
        );
        assert_eq!(outcome(failed(false), 1, false), Outcome::Failed("connect"));
        assert_eq!(outcome(Delivery::Sent, 1, false), Outcome::Sent);
        assert_eq!(
            outcome(Delivery::NoServer, 1, false),
            Outcome::Skipped("no_mail_server")
        );
    }

    #[test]
    fn an_email_waits_for_the_next_days_emails_and_not_for_ever() {
        assert_eq!(
            outcome(Delivery::UsedUp, ATTEMPTS, false),
            Outcome::Waits("daily_limit", NEXT_DAY)
        );
        assert_eq!(
            outcome(Delivery::UsedUp, 1, true),
            Outcome::Failed("daily_limit")
        );
    }
}
