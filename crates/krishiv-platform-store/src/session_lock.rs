// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A lock for work that takes several transactions and a call to another system between them.
//!
//! It is a Postgres *session* advisory lock on a connection of its own: a transaction's lock would hold a transaction
//! open during the call, and a pooled connection could go back to the pool with the lock. The database frees it when
//! the connection ends, so a process that dies holds nothing.
//!
//! **A lost connection is a lost lock**: another process may then hold it. Ask [`SessionLock::check`] before each step
//! that must not run twice.

use sqlx::{Connection as _, PgConnection};
use uuid::Uuid;

use crate::{Store, StoreError};

/// A held lock. Dropping it closes its connection, which frees it.
#[derive(Debug)]
pub struct SessionLock {
    conn: PgConnection,
    key: String,
}

impl Store {
    /// Takes the lock of `what` on the object `id`, or answers `None` at once where another holds it.
    ///
    /// # Errors
    /// The database refused the connection or the statement.
    pub async fn session_lock(
        &self,
        what: &str,
        id: Uuid,
    ) -> Result<Option<SessionLock>, StoreError> {
        let key = format!("{what}:{id}");
        let mut conn = self.app_connection().await?;
        let taken: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                .bind(&key)
                .fetch_one(&mut conn)
                .await?;
        if taken {
            Ok(Some(SessionLock { conn, key }))
        } else {
            conn.close().await?;
            Ok(None)
        }
    }
}

impl SessionLock {
    /// Asks the database, on the lock's own connection, whether this session still holds the lock.
    ///
    /// # Errors
    /// [`StoreError::Database`] when the connection is lost, and [`StoreError::Refused`] when the session does not
    /// hold the lock. The holder stops in both cases.
    pub async fn check(&mut self) -> Result<(), StoreError> {
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks, hashtextextended($1, 0) AS k(key) \
             WHERE locktype = 'advisory' AND pid = pg_backend_pid() AND granted AND objsubid = 1 \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database()) \
             AND (classid::bigint << 32 | objid::bigint) = k.key)",
        )
        .bind(&self.key)
        .fetch_one(&mut self.conn)
        .await?;
        if held {
            Ok(())
        } else {
            Err(StoreError::Refused(
                "the session no longer holds its lock".to_owned(),
            ))
        }
    }

    /// Frees the lock and closes its connection. The lock is free also when this fails.
    pub async fn release(self) {
        // The end of the session frees the lock, whether or not the server heard a goodbye.
        drop(self.conn.close().await);
    }
}
