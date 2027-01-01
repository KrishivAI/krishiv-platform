// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why a member's start is still waiting: an event ([`START_WAITING`]) with the backend's own words, written when
//! the start is put off and not again while the words are the same. A start that goes on writes its next event, so
//! the member waits exactly while this event is its newest one, and nothing has to be cleared.

use jiff::Timestamp;
use krishiv_platform_store::StoreError;
use uuid::Uuid;

use super::Fenced;

/// The event of a start that is put off and tried again until the start timeout.
pub const START_WAITING: &str = "MemberStartWaiting";

/// The event of a member that waited for a user of `compute.local_users` and has it now: the wait is over.
pub const USER_TAKEN: &str = "MemberUserTaken";

impl Fenced {
    /// What the member's start waits for, when its newest event says that it waits.
    ///
    /// # Errors
    /// The database.
    pub async fn start_wait(&mut self, member_id: Uuid) -> Result<Option<String>, StoreError> {
        let k = self.claim.key;
        let newest = sqlx::query!(
            "SELECT reason, message FROM compute_events \
             WHERE org_id = $1 AND workspace_id = $2 AND compute_id = $3 AND member_id = $4 \
             ORDER BY seq DESC LIMIT 1",
            k.org_id,
            k.workspace_id,
            k.compute_id,
            member_id,
        )
        .fetch_optional(&mut *self.tx)
        .await?;
        Ok(newest
            .filter(|e| e.reason == START_WAITING)
            .map(|e| e.message))
    }

    /// Records that the member's start waits for `message`: `false`, and nothing written, when its newest event
    /// says so already.
    ///
    /// # Errors
    /// The database.
    pub async fn start_waits(
        &mut self,
        compute_name: &str,
        member_id: Uuid,
        message: &str,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        if self.start_wait(member_id).await?.as_deref() == Some(message) {
            return Ok(false);
        }
        self.event(compute_name, Some(member_id), START_WAITING, message, at)
            .await?;
        Ok(true)
    }
}
