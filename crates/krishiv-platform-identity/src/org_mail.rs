// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The organization's mail server (table `org_mail`) and the emails it sends: an invitation and a reset, which carry
//! the same one-use link the admin sees, and the admin's test. `krishiv-platform-mail` speaks to the server.
//!
//! **A reset is emailed only when the admin asks**, to the address they give: its link replaces the credentials of an
//! account in use, and nothing proves that a stored address is still, or ever was, the person's.
//!
//! **An email never decides anything.** It is sent after the change is committed; whatever happens to it, the change
//! stays and the answer has the link. [`EmailResult`] says what happened, never in the server's words.
//!
//! **The password** is sealed by the install's secrets store ([`PasswordSealer`]) for one organization, host, port and
//! user name, so a password that was set for one server is never shown to another.
//!
//! **The day's limit** ([`OrgMailer::new`]) counts every email that is taken on, sent or not, by UTC day in the
//! organization's row.

use std::fmt;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::AnswerBy;
use krishiv_platform_mail::{Encryption, Mail, Reason, Sender, Server, escape_html};
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::Secret;
use krishiv_platform_types::log::Cause;
use sqlx::PgConnection;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::auth::InvitationPurpose;
use crate::org::{EmailReason, EmailResult, MailServer, OneUseCode};
use crate::routes::AuthApi;

/// The emails an organization may send in a day, unless the operator sets another number.
pub const DAILY_LIMIT: u32 = 50;

/// The time an email may take with the reads of its settings: the sender's own deadline and some room, well within a
/// request's, so the answer with the one-use link is never lost to a store that hangs.
const DEADLINE: Duration = Duration::from_secs(15);

/// What an email leaves of its request's time: the answer with the one-use link still has to be written.
const ROOM: Duration = Duration::from_secs(2);

/// The time an email of a request may take that must be answered at `due`: a slow change before it leaves it less.
fn time_left(due: AnswerBy) -> Duration {
    due.left(ROOM).min(DEADLINE)
}

/// What a sealed password is bound to.
#[derive(Debug, Clone, Copy)]
pub struct PasswordOf<'a> {
    /// The organization.
    pub org_id: Uuid,
    /// The server's host.
    pub host: &'a str,
    /// The server's port.
    pub port: u16,
    /// The user name the password belongs to.
    pub username: &'a str,
}

/// Why a password cannot be sealed or opened now, for the log.
#[derive(Debug, thiserror::Error)]
#[error("the mail password cannot be sealed or opened: {}", .0.as_str())]
pub struct SealUnavailable(pub Cause);

/// What a [`PasswordSealer`] answers.
pub type SealFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, SealUnavailable>> + Send + 'a>>;

/// Seals and opens mail passwords. Not to be called inside an open transaction: the store takes its own connection.
pub trait PasswordSealer: Send + Sync + fmt::Debug {
    /// The sealed form of `password`.
    fn seal<'a>(&'a self, of: PasswordOf<'a>, password: &'a Secret) -> SealFuture<'a, Vec<u8>>;

    /// The password in `sealed`.
    fn open<'a>(
        &'a self,
        of: PasswordOf<'a>,
        sealed: &'a [u8],
    ) -> SealFuture<'a, Zeroizing<Vec<u8>>>;
}

/// Sends an organization's emails.
#[derive(Debug, Clone)]
pub struct OrgMailer {
    sender: Sender,
    sealer: Option<Arc<dyn PasswordSealer>>,
    limit: u32,
    /// See [`OrgMailer::for_alerts`].
    for_alerts: bool,
}

/// The stored server, with its password still sealed.
#[derive(Clone, sqlx::FromRow)]
pub(crate) struct Row {
    pub(crate) host: String,
    pub(crate) port: i32,
    pub(crate) encryption: String,
    pub(crate) username: Option<String>,
    pub(crate) password: Option<Vec<u8>>,
    pub(crate) from_address: String,
    pub(crate) from_name: String,
    pub(crate) version: i64,
    pub(crate) set_at: String,
    /// The day that the count is of, and once an email is reserved the day it counts for.
    count_day: Option<String>,
}

impl Row {
    /// The port and encryption as the sender has them; `None` for a row this program cannot read.
    fn parts(&self) -> Option<(u16, Encryption)> {
        Some((
            u16::try_from(self.port).ok()?,
            Encryption::parse(&self.encryption)?,
        ))
    }

    /// The server as the API shows it: that there is a password, never the password.
    pub(crate) fn shown(self) -> Option<MailServer> {
        let (port, encryption) = self.parts()?;
        Some(MailServer {
            host: self.host,
            port,
            encryption,
            has_password: self.password.is_some(),
            username: self.username,
            from_address: self.from_address,
            from_name: self.from_name,
            version: self.version,
            set_at: self.set_at,
        })
    }
}

/// The columns of a [`Row`].
macro_rules! columns {
    () => {
        "host, port, encryption, username, password, from_address, from_name, version, \
         to_char(set_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS set_at, \
         count_day::text AS count_day"
    };
}

/// The organization's mail server; `None` when none is set.
///
/// # Errors
/// The database.
pub(crate) async fn read(
    conn: &mut PgConnection,
    org_id: Uuid,
) -> Result<Option<Row>, sqlx::Error> {
    sqlx::query_as(concat!(
        "SELECT ",
        columns!(),
        " FROM org_mail WHERE org_id = $1 AND host IS NOT NULL"
    ))
    .bind(org_id)
    .fetch_optional(conn)
    .await
}

/// Takes one email of today and gives the server to send it through, both in one statement: a server that is set
/// or deleted meanwhile is never the one before. Else why nothing may be sent: the day's `limit` is reached, or there is
/// no server.
async fn reserve(
    conn: &mut PgConnection,
    org_id: Uuid,
    limit: u32,
) -> Result<Result<Row, EmailResult>, sqlx::Error> {
    let row: Option<Row> = sqlx::query_as(concat!(
        "UPDATE org_mail SET \
             day_count = CASE WHEN count_day = d.today THEN day_count + 1 ELSE 1 END, count_day = d.today \
         FROM (SELECT (clock_timestamp() AT TIME ZONE 'UTC')::date AS today) d \
         WHERE org_id = $1 AND host IS NOT NULL \
           AND (CASE WHEN count_day = d.today THEN day_count ELSE 0 END) < $2 \
         RETURNING ",
        columns!()
    ))
    .bind(org_id)
    .bind(i64::from(limit))
    .fetch_optional(&mut *conn)
    .await?;
    Ok(match row {
        Some(row) => Ok(row),
        None if read(conn, org_id).await?.is_some() => {
            Err(EmailResult::failed(EmailReason::DailyLimit))
        }
        None => Err(EmailResult::not_configured()),
    })
}

/// Takes back one email that [`reserve`] counted on `day`; a day that is over needs none back.
async fn uncount(store: &Store, org_id: Uuid, day: Option<&str>) -> Result<(), StoreError> {
    let mut tx = store.organization(org_id).await?;
    sqlx::query(
        "UPDATE org_mail SET day_count = day_count - 1 \
         WHERE org_id = $1 AND day_count > 0 AND count_day::text = $2",
    )
    .bind(org_id)
    .bind(day)
    .execute(&mut *tx)
    .await?;
    tx.commit().await
}

impl OrgMailer {
    /// A mailer over `sender` that sends at most `limit` emails a day for each organization. Without a `sealer` (an
    /// install with no root key) a server that needs a password cannot be set.
    #[must_use]
    pub fn new(sender: Sender, sealer: Option<Arc<dyn PasswordSealer>>, limit: u32) -> Self {
        Self {
            sender,
            sealer,
            limit,
            for_alerts: false,
        }
    }

    /// This mailer for emails that no person asked for: it stops at four fifths of the day's limit, so alerts never use
    /// up the emails that invitations need. They are tried again without anybody asking, so an attempt that the server
    /// did not take is not counted: a server that is away for minutes would use up the day.
    #[must_use]
    pub fn for_alerts(&self) -> Self {
        Self {
            limit: self.limit - self.limit.div_ceil(5),
            for_alerts: true,
            ..self.clone()
        }
    }

    pub(crate) fn sender(&self) -> &Sender {
        &self.sender
    }

    pub(crate) fn sealer(&self) -> Option<&dyn PasswordSealer> {
        self.sealer.as_deref()
    }

    /// Sends `mail` through the organization's server and says what happened. Holds no database connection while it
    /// speaks to the server.
    pub async fn send(&self, store: &Store, org_id: Uuid, mail: &Mail) -> EmailResult {
        in_time(async {
            let mut tx = store.organization(org_id).await?;
            let reserved = self.reserve(&mut tx, org_id).await?;
            tx.commit().await?;
            let row = match reserved {
                Ok(row) => row,
                Err(stopped) => return Ok(stopped),
            };
            let day = row.count_day.clone();
            let (result, maybe_taken) = self.speak(org_id, row, mail).await;
            if self.for_alerts
                && !maybe_taken
                && let Err(error) = uncount(store, org_id, day.as_deref()).await
            {
                // One email less today.
                tracing::warn!(cause = %krishiv_platform_api::store_cause(&error), "an email that was not sent stays counted");
            }
            Ok(result)
        })
        .await
    }

    /// Takes one email of the day in the caller's transaction, which it commits before [`OrgMailer::deliver`]; else
    /// why nothing may be sent.
    pub(crate) async fn reserve(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
    ) -> Result<Result<Row, EmailResult>, sqlx::Error> {
        reserve(conn, org_id, self.limit).await
    }

    /// Sends `mail` through the server that [`OrgMailer::reserve`] gave: whoever records the server records the one
    /// that is used. Ends in time for an answer at `due`.
    pub(crate) async fn deliver(
        &self,
        org_id: Uuid,
        row: Row,
        mail: &Mail,
        due: AnswerBy,
    ) -> EmailResult {
        match tokio::time::timeout(time_left(due), self.speak(org_id, row, mail)).await {
            Ok((result, _)) => result,
            Err(_) => EmailResult::failed(EmailReason::Timeout),
        }
    }

    /// What happened to `mail`, and whether the server may have taken it.
    async fn speak(&self, org_id: Uuid, row: Row, mail: &Mail) -> (EmailResult, bool) {
        let Some(server) = self.opened(org_id, row).await else {
            return (EmailResult::failed(EmailReason::SettingsUnreadable), false);
        };
        match self.sender.send(&server, mail).await {
            Ok(()) => (EmailResult::sent(), true),
            Err(failure) => (
                EmailResult {
                    smtp_code: failure.code,
                    ..EmailResult::failed(failure.reason.into())
                },
                failure.maybe_taken,
            ),
        }
    }

    /// The row as a server with its password opened; `None` when it cannot be read.
    async fn opened(&self, org_id: Uuid, row: Row) -> Option<Server> {
        let (port, encryption) = row.parts()?;
        let login = match (row.username, row.password) {
            (Some(username), Some(sealed)) => {
                let of = PasswordOf {
                    org_id,
                    host: &row.host,
                    port,
                    username: &username,
                };
                let bytes = match self.sealer()?.open(of, &sealed).await {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        let cause = error.0;
                        tracing::warn!(%cause, "a mail password was not opened");
                        return None;
                    }
                };
                let password = std::str::from_utf8(&bytes).ok()?;
                Some((username, Secret::new(password)))
            }
            _ => None,
        };
        Some(Server {
            host: row.host,
            port,
            encryption,
            login,
            from_address: row.from_address,
            from_name: row.from_name,
        })
    }
}

impl From<Reason> for EmailReason {
    fn from(reason: Reason) -> Self {
        match reason {
            Reason::Settings => Self::SettingsRefused,
            Reason::Unresolved => Self::Unresolved,
            Reason::AddressRefused => Self::AddressRefused,
            Reason::Connect => Self::Connect,
            Reason::Tls => Self::Tls,
            Reason::SignIn => Self::SignIn,
            Reason::SenderRefused => Self::SenderRefused,
            Reason::RecipientRefused => Self::RecipientRefused,
            Reason::MessageRefused => Self::MessageRefused,
            Reason::Timeout => Self::Timeout,
            Reason::Protocol => Self::Protocol,
        }
    }
}

/// What `sending` answers within the [`DEADLINE`].
async fn in_time(sending: impl Future<Output = Result<EmailResult, StoreError>>) -> EmailResult {
    match tokio::time::timeout(DEADLINE, sending).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => {
            log_unread(&error);
            EmailResult::failed(EmailReason::SettingsUnreadable)
        }
        Err(_) => EmailResult::failed(EmailReason::Timeout),
    }
}

/// Who a letter is about: the organization's name, the inviter's name, the person's name and address.
type Names = (String, String, String, String);

/// What a one-use link is sent for.
pub(crate) enum Letter {
    /// An invitation, to the address the admin gave when they added the person.
    Invitation,
    /// A reset, to the address the admin gave with it.
    Reset {
        /// That address.
        to: String,
    },
}

/// Sends `code` to its person, by the admin `by`, and puts what happened in it. Called after the code's transaction
/// is committed; never fails, and ends in time for an answer at `due`: that answer is the only one with the link.
pub(crate) async fn send_code(
    api: &AuthApi,
    org_id: Uuid,
    person: Uuid,
    by: Uuid,
    what: Letter,
    code: &mut OneUseCode,
    due: AnswerBy,
) {
    let Some(mailer) = api.mailer() else { return };
    let store = api.store();
    // One deadline for the names and the email: the answer with the link waits for both.
    let sent = tokio::time::timeout(time_left(due), async {
        match names(store, org_id, person, by).await {
            Ok(Some(mut names)) => {
                let purpose = match what {
                    Letter::Invitation => InvitationPurpose::Invite,
                    Letter::Reset { to } => {
                        names.3 = to;
                        InvitationPurpose::Reset
                    }
                };
                let mail = letter(purpose, &names, code);
                Some(mailer.send(store, org_id, &mail).await)
            }
            Ok(None) => None,
            Err(error) => {
                log_unread(&error);
                Some(EmailResult::failed(EmailReason::SettingsUnreadable))
            }
        }
    })
    .await
    .unwrap_or_else(|_| Some(EmailResult::failed(EmailReason::Timeout)));
    if let Some(sent) = sent {
        code.email = sent;
    }
}

fn log_unread(error: &StoreError) {
    let cause = krishiv_platform_api::store_cause(error);
    tracing::warn!(%cause, "an email was not sent: its settings were not read");
}

/// The names of a letter; `None` when the organization has no mail server or the person is gone.
async fn names(
    store: &Store,
    org_id: Uuid,
    person: Uuid,
    by: Uuid,
) -> Result<Option<Names>, StoreError> {
    let mut tx = store.organization(org_id).await?;
    let names = sqlx::query_as(
        "SELECT o.name, coalesce(b.name, ''), p.name, p.email \
         FROM org_mail m \
         JOIN organizations o ON o.id = m.org_id \
         JOIN principals p ON p.org_id = m.org_id AND p.id = $2 AND p.kind = 'person' \
         LEFT JOIN principals b ON b.org_id = m.org_id AND b.id = $3 \
         WHERE m.org_id = $1 AND m.host IS NOT NULL",
    )
    .bind(org_id)
    .bind(person)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(names)
}

/// `name` on one line.
fn line(name: &str) -> String {
    name.replace(char::is_control, " ")
}

/// The invitation or reset email: who asked, the link, when it ends.
fn letter(purpose: InvitationPurpose, names: &Names, code: &OneUseCode) -> Mail {
    let (organization, by, person) = (line(&names.0), line(&names.1), line(&names.2));
    let by = if by.is_empty() {
        "An administrator".to_owned()
    } else {
        by
    };
    let (subject, sentence, action) = match purpose {
        InvitationPurpose::Invite => (
            format!("Join {organization} on Krishiv"),
            format!("{by} invites you to {organization} on Krishiv."),
            "Accept the invitation",
        ),
        InvitationPurpose::Reset => (
            format!("Set up your sign-in for {organization} again"),
            format!("{by} reset your sign-in for {organization} on Krishiv."),
            "Set up your sign-in",
        ),
    };
    let url = code.url.expose();
    let end = until(&code.expires_at);
    let once = format!("The link works once, until {end}.");
    let ignore = "If you did not expect this email, ignore it and do not share the link.";
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><body>\n<p>Hello {},</p>\n<p>{}</p>\n<p><a href=\"{url}\">{action}</a></p>\n\
         <p>Or open this address: {url}</p>\n<p>{once}</p>\n<p>{ignore}</p>\n</body></html>\n",
        escape_html(&person),
        escape_html(&sentence),
        url = escape_html(url),
    );
    Mail {
        to: names.3.clone(),
        subject,
        text: format!("Hello {person},\n\n{sentence}\n\n{action}:\n{url}\n\n{once}\n\n{ignore}\n"),
        html,
    }
}

/// `2026-01-31T09:05:00.000000Z` as `2026-01-31 09:05 UTC`; another text as it is.
fn until(at: &str) -> String {
    match (at.get(..10), at.get(10..11), at.get(11..16)) {
        (Some(day), Some("T"), Some(time)) => format!("{day} {time} UTC"),
        _ => at.to_owned(),
    }
}

/// The test email to the admin `to` of `organization`.
pub(crate) fn test_letter(organization: &str, to: String) -> Mail {
    let sentence = format!(
        "This is a test from Krishiv. The mail server of {} works.",
        line(organization)
    );
    Mail {
        to,
        subject: "Krishiv test email".to_owned(),
        html: format!(
            "<!DOCTYPE html>\n<html lang=\"en\"><body><p>{}</p></body></html>\n",
            escape_html(&sentence)
        ),
        text: format!("{sentence}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code() -> OneUseCode {
        OneUseCode {
            code: Secret::new("code-1"),
            url: Secret::new("https://krishiv.example/invite/code-1"),
            expires_at: "2027-01-06T09:05:00.000000Z".to_owned(),
            email: EmailResult::not_configured(),
        }
    }

    #[test]
    fn a_letter_has_the_names_the_link_and_the_end() {
        let names = (
            "Acme <b>\r\nBcc: x@example.com".to_owned(),
            "Ana & Co".to_owned(),
            "Bo".to_owned(),
            "bo@example.com".to_owned(),
        );
        let mail = letter(InvitationPurpose::Invite, &names, &code());
        assert_eq!(mail.to, "bo@example.com");
        assert_eq!(mail.subject, "Join Acme <b>  Bcc: x@example.com on Krishiv");
        for part in [&mail.text, &mail.html] {
            assert!(part.contains("https://krishiv.example/invite/code-1"));
            assert!(part.contains("until 2027-01-06 09:05 UTC"));
        }
        assert!(mail.text.contains("Ana & Co invites you to Acme <b>"));
        assert!(
            mail.html
                .contains("Ana &amp; Co invites you to Acme &lt;b&gt;")
        );
        assert!(!mail.html.contains("<b>"));
        let reset = letter(InvitationPurpose::Reset, &names, &code());
        assert!(reset.text.contains("Ana & Co reset your sign-in"));
    }

    #[test]
    fn a_letter_without_an_inviter_names_an_administrator() {
        let names = ("Acme".into(), String::new(), "Bo".into(), "b@c.de".into());
        let mail = letter(InvitationPurpose::Invite, &names, &code());
        assert!(mail.text.contains("An administrator invites you to Acme"));
    }
}
