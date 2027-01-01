// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The alerts' way to an organization's mail server: the dashboards module writes the emails, the identity module's
//! mailer sends them.

use krishiv_platform_dashboards::alert_mails::{Delivery, MailOut};
use krishiv_platform_identity::org::{EmailOutcome, EmailReason, EmailResult};
use krishiv_platform_identity::org_mail::OrgMailer;
use krishiv_platform_mail::Mail;
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use uuid::Uuid;

/// Sends the alerts' emails through each organization's own mail server.
#[derive(Debug)]
pub(crate) struct AlertMailOut {
    store: Store,
    mailer: OrgMailer,
}

impl AlertMailOut {
    pub(crate) fn new(store: Store, mailer: &OrgMailer) -> Self {
        Self {
            store,
            mailer: mailer.for_alerts(),
        }
    }
}

impl MailOut for AlertMailOut {
    fn send<'a>(&'a self, org_id: Uuid, mail: &'a Mail) -> BoxFuture<'a, Delivery> {
        Box::pin(async move { delivery(self.mailer.send(&self.store, org_id, mail).await) })
    }
}

/// Another attempt does not help when the server refused for good (5xx).
fn delivery(result: EmailResult) -> Delivery {
    match result.outcome {
        EmailOutcome::Sent => Delivery::Sent,
        // `NotRequested` is an answer of the people routes; the mailer never gives it.
        EmailOutcome::NotConfigured | EmailOutcome::NotRequested => Delivery::NoServer,
        EmailOutcome::Failed if result.reason == Some(EmailReason::DailyLimit) => Delivery::UsedUp,
        EmailOutcome::Failed => Delivery::Failed {
            reason: result.reason.map_or("failed", EmailReason::as_str),
            again: result.smtp_code.is_none_or(|code| code < 500),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_may_pass_is_tried_again() {
        assert_eq!(delivery(EmailResult::sent()), Delivery::Sent);
        assert_eq!(delivery(EmailResult::not_configured()), Delivery::NoServer);
        assert_eq!(
            delivery(EmailResult::failed(EmailReason::DailyLimit)),
            Delivery::UsedUp
        );
        for (reason, smtp_code, again) in [
            (EmailReason::Connect, None, true),
            (EmailReason::RecipientRefused, Some(451), true),
            (EmailReason::RecipientRefused, Some(550), false),
        ] {
            let result = EmailResult {
                smtp_code,
                ..EmailResult::failed(reason)
            };
            assert_eq!(
                delivery(result),
                Delivery::Failed {
                    reason: reason.as_str(),
                    again
                }
            );
        }
    }
}
