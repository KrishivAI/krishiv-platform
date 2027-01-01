// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Dropping the replication slot and the publication that a pipeline made on a customer's database.
//!
//! A name alone does not prove that a slot is ours: a restored or cloned server has the same names. So the statement
//! that drops also compares the server's system identifier, the database, the slot's kind and its plugin, and it does
//! so itself, not a statement before it. What differs is told by its [`Field`] and is left alone.
//!
//! Nothing here ends the session of a reader: a slot in use answers [`Fate::InUse`], and the caller asks again later.

use std::time::Duration;

use tokio_postgres::{Client, SimpleQueryMessage};

use crate::pg_check::broken;
use crate::reason::Reason;

/// Longest name Postgres takes.
const MAX_NAME: usize = 63;
/// The output plugin of every slot that the engine makes.
const PLUGIN: &str = "pgoutput";

/// Whether `name` is one that the platform gives a slot: nothing in it needs a quote.
pub(crate) fn is_plain(name: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    !name.is_empty() && name.len() <= MAX_NAME && name.bytes().all(plain)
}

/// What to drop, and the server it must be on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Doomed {
    name: String,
    system_identifier: String,
    database: String,
    publication: bool,
}

impl Doomed {
    /// The slot `name` in `database` of the server with this system identifier, and with `publication` also the
    /// publication of the same name. A publication that the customer provided is never named here.
    ///
    /// `None` when a name or the identifier is not one that the platform writes: both stand in statements.
    #[must_use]
    pub fn new(
        name: &str,
        system_identifier: &str,
        database: &str,
        publication: bool,
    ) -> Option<Self> {
        let identified = !system_identifier.is_empty()
            && system_identifier.len() <= 20
            && system_identifier.bytes().all(|b| b.is_ascii_digit());
        (is_plain(name) && identified).then(|| Self {
            name: name.to_owned(),
            system_identifier: system_identifier.to_owned(),
            database: database.to_owned(),
            publication,
        })
    }
}

/// What of an object is not as the platform recorded it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    /// Another server, or a role that may not read which server it is.
    SystemIdentifier,
    /// Another database.
    Database,
    /// A physical slot, or another output plugin.
    Plugin,
    /// A publication of another role.
    Owner,
}

impl Field {
    /// The word that the API and the audit record use.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SystemIdentifier => "system_identifier",
            Self::Database => "database",
            Self::Plugin => "plugin",
            Self::Owner => "owner",
        }
    }
}

/// What became of one object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// It was not there.
    Absent,
    /// It was there, and is gone.
    Dropped,
    /// It is not the one that was recorded, and stays.
    Differs(Field),
    /// A reader holds the slot; it stays.
    InUse,
    /// It was not looked at, because the slot stays or because the publication is the customer's.
    Untouched,
}

/// What a drop did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dropped {
    /// The slot.
    pub slot: Fate,
    /// The publication.
    pub publication: Fate,
    /// The position that the slot's reader had confirmed, when there was a slot.
    pub confirmed_lsn: Option<String>,
}

impl Dropped {
    /// Whether nothing of the two is left that the platform has to drop.
    #[must_use]
    pub const fn is_finished(&self) -> bool {
        matches!(self.slot, Fate::Absent | Fate::Dropped)
            && matches!(
                self.publication,
                Fate::Absent | Fate::Dropped | Fate::Untouched
            )
    }

    /// The field that differs, when that is why something stays.
    #[must_use]
    pub const fn differs(&self) -> Option<Field> {
        match (self.slot, self.publication) {
            (Fate::Differs(field), _) | (_, Fate::Differs(field)) => Some(field),
            _ => None,
        }
    }
}

/// Opens a transaction with a timeout and a search path that holds no function of the customer's. A `SET` of the
/// session would outlive the task on a pooler.
pub(crate) fn begin(statement_timeout: Duration) -> String {
    // Zero would be no limit.
    let millis = statement_timeout.as_millis().clamp(1, 2_147_483_647);
    format!(
        "BEGIN; SET LOCAL statement_timeout = {millis}; SET LOCAL lock_timeout = {millis}; \
         SET LOCAL search_path = pg_catalog"
    )
}

/// The slot as it is: position, in use, kind and plugin agree, database agrees.
fn look_at_slot(doomed: &Doomed) -> String {
    format!(
        "SELECT confirmed_flush_lsn::text, active, slot_type = 'logical' AND plugin = '{PLUGIN}', \
         database = current_database() FROM pg_replication_slots WHERE slot_name = '{}'",
        doomed.name
    )
}

/// Drops the slot if everything agrees at that moment, and answers a row if it did.
fn drop_slot(doomed: &Doomed) -> String {
    format!(
        "SELECT pg_drop_replication_slot(slot_name) FROM pg_replication_slots \
         WHERE slot_name = '{}' AND slot_type = 'logical' AND plugin = '{PLUGIN}' \
         AND database = current_database() AND NOT active \
         AND (SELECT system_identifier::text FROM pg_control_system()) = '{}'",
        doomed.name, doomed.system_identifier
    )
}

fn look_at_publication(doomed: &Doomed) -> String {
    format!(
        "SELECT pg_get_userbyid(pubowner) = current_user FROM pg_publication WHERE pubname = '{}'",
        doomed.name
    )
}

/// Drops what `doomed` names, in one session of the login that follows changes. The caller has spawned the
/// [`crate::Driver`] and bounds the whole call; each statement may take `statement_timeout`. To run it again after
/// it was cut off anywhere is safe: what is gone answers [`Fate::Absent`].
///
/// # Errors
/// The [`Reason`] of the statement that failed. The slot may be gone by then.
pub async fn drop_objects(
    client: &Client,
    doomed: &Doomed,
    statement_timeout: Duration,
) -> Result<Dropped, Reason> {
    let begin = begin(statement_timeout);
    let (slot, confirmed_lsn) =
        in_transaction(client, &begin, drop_the_slot(client, doomed)).await?;
    let finished = matches!(slot, Fate::Absent | Fate::Dropped);
    let publication = if finished && doomed.publication {
        in_transaction(client, &begin, drop_the_publication(client, doomed)).await?
    } else {
        Fate::Untouched
    };
    Ok(Dropped {
        slot,
        publication,
        confirmed_lsn,
    })
}

/// Runs `work` between `begin` and its end. Nothing runs before the first poll of `work`, so `begin` comes first.
pub(crate) async fn in_transaction<T>(
    client: &Client,
    begin: &str,
    work: impl Future<Output = Result<T, Reason>>,
) -> Result<T, Reason> {
    run(client, begin).await?;
    match work.await {
        Ok(done) => {
            run(client, "COMMIT").await?;
            Ok(done)
        }
        Err(reason) => {
            // The connection is the task's own and is closed after it; a rollback that fails changes nothing.
            drop(run(client, "ROLLBACK").await);
            Err(reason)
        }
    }
}

/// The field of the server that is not as recorded.
async fn other_server(client: &Client, doomed: &Doomed) -> Result<Option<Field>, Reason> {
    let database = first(client, "SELECT current_database()").await?;
    if value(&database.ok_or_else(broken)?, 0)? != doomed.database {
        return Ok(Some(Field::Database));
    }
    run(client, "SAVEPOINT identity").await?;
    let identity = "SELECT system_identifier::text FROM pg_control_system()";
    match first(client, identity).await {
        Ok(Some(row)) if value(&row, 0)? == doomed.system_identifier => Ok(None),
        Ok(_) => Ok(Some(Field::SystemIdentifier)),
        Err(Reason::PermissionDenied) => {
            run(client, "ROLLBACK TO SAVEPOINT identity").await?;
            Ok(Some(Field::SystemIdentifier))
        }
        Err(other) => Err(other),
    }
}

async fn drop_the_slot(client: &Client, doomed: &Doomed) -> Result<(Fate, Option<String>), Reason> {
    // Before the slot is looked for: on another server it is absent, which must not read as done.
    if let Some(field) = other_server(client, doomed).await? {
        return Ok((Fate::Differs(field), None));
    }
    let Some(row) = first(client, &look_at_slot(doomed)).await? else {
        return Ok((Fate::Absent, None));
    };
    let confirmed = row.first().cloned().flatten();
    if !flag(&row, 2)? {
        return Ok((Fate::Differs(Field::Plugin), confirmed));
    }
    if !flag(&row, 3)? {
        return Ok((Fate::Differs(Field::Database), confirmed));
    }
    if flag(&row, 1)? {
        return Ok((Fate::InUse, confirmed));
    }
    let fate = match first(client, &drop_slot(doomed)).await {
        Ok(Some(_)) => Fate::Dropped,
        // It changed since the look: the next try tells how.
        Ok(None) => Fate::InUse,
        // object_in_use. It ended the transaction, whose commit is then a rollback: there is nothing to keep.
        Err(Reason::ServerError(state)) if state == "55006" => Fate::InUse,
        Err(other) => return Err(other),
    };
    Ok((fate, confirmed))
}

async fn drop_the_publication(client: &Client, doomed: &Doomed) -> Result<Fate, Reason> {
    if let Some(field) = other_server(client, doomed).await? {
        return Ok(Fate::Differs(field));
    }
    let Some(row) = first(client, &look_at_publication(doomed)).await? else {
        return Ok(Fate::Absent);
    };
    if !flag(&row, 0)? {
        return Ok(Fate::Differs(Field::Owner));
    }
    // Postgres itself lets only the owner drop it, so a change of owner since the look is refused there.
    run(
        client,
        &format!("DROP PUBLICATION IF EXISTS \"{}\"", doomed.name),
    )
    .await?;
    Ok(Fate::Dropped)
}

async fn run(client: &Client, sql: &str) -> Result<(), Reason> {
    crate::pg_check::run(client, sql).await
}

/// The first row of `sql`, by the simple protocol: it leaves no prepared statement on a pooler. Every statement here
/// answers one row at most.
pub(crate) async fn first(
    client: &Client,
    sql: &str,
) -> Result<Option<Vec<Option<String>>>, Reason> {
    let messages = client
        .simple_query(sql)
        .await
        .map_err(|e| Reason::of_query(&e))?;
    for message in messages {
        if let SimpleQueryMessage::Row(row) = message {
            return (0..row.len())
                .map(|column| {
                    let value = row.try_get(column).map_err(|_| broken())?;
                    Ok(value.map(str::to_owned))
                })
                .collect::<Result<Vec<_>, _>>()
                .map(Some);
        }
    }
    Ok(None)
}

pub(crate) fn value(row: &[Option<String>], column: usize) -> Result<&str, Reason> {
    row.get(column)
        .and_then(Option::as_deref)
        .ok_or_else(broken)
}

pub(crate) fn flag(row: &[Option<String>], column: usize) -> Result<bool, Reason> {
    // A physical slot has no plugin and no database: null is "does not agree".
    match row.get(column).ok_or_else(broken)?.as_deref() {
        Some("t") => Ok(true),
        Some("f") | None => Ok(false),
        Some(_) => Err(broken()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_name_and_an_identifier_that_the_platform_writes_reach_a_statement() {
        let id = "7300000000000000001";
        assert!(Doomed::new("krishiv_01", id, "My \"db\"", true).is_some());
        for (name, id) in [
            ("", id),
            ("a'b", id),
            ("a\"b", id),
            ("A", id),
            (&*"a".repeat(MAX_NAME + 1), id),
            ("krishiv_01", ""),
            ("krishiv_01", "1' OR '1'='1"),
        ] {
            assert_eq!(Doomed::new(name, id, "db", true), None, "{name} {id}");
        }
    }

    #[test]
    fn the_statement_that_drops_compares_everything_itself() -> Result<(), &'static str> {
        let doomed = Doomed::new("krishiv_01", "73", "db", true).ok_or("a fine name")?;
        let sql = drop_slot(&doomed);
        for part in [
            "slot_name = 'krishiv_01'",
            "plugin = 'pgoutput'",
            "slot_type = 'logical'",
            "database = current_database()",
            "NOT active",
            "= '73'",
        ] {
            assert!(sql.contains(part), "{part}");
        }
        Ok(())
    }

    #[test]
    fn a_drop_is_finished_only_when_nothing_of_ours_is_left() {
        let dropped = |slot, publication| Dropped {
            slot,
            publication,
            confirmed_lsn: None,
        };
        assert!(dropped(Fate::Absent, Fate::Dropped).is_finished());
        assert!(dropped(Fate::Dropped, Fate::Untouched).is_finished());
        assert!(!dropped(Fate::InUse, Fate::Untouched).is_finished());
        let other = dropped(Fate::Dropped, Fate::Differs(Field::Owner));
        assert!(!other.is_finished());
        assert_eq!(other.differs(), Some(Field::Owner));
    }
}
