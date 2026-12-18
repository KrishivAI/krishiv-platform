// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Webhooks' rows (`api.md` section 8a). So far: the hold that keeps the outbox's rows an endpoint has not been
//! sent.

use jiff::Timestamp;

use crate::outbox::Hold;
use crate::queue::housekeeping::BoxFuture;
use crate::{CrossOrgTx, StoreError};

/// Keeps every outbox row after the oldest `position` of an `active` endpoint (D 4 a); the removal still takes a
/// row older than [`KEEP_AT_MOST`](crate::outbox::KEEP_AT_MOST). A `paused` or `failing` endpoint holds nothing.
///
/// Positions are one sequence for the install, so the sender moves `position` past the events it does not send:
/// an endpoint left behind would hold other workspaces' rows too, for up to the day.
#[derive(Debug, Clone, Copy, Default)]
pub struct EndpointHold;

impl Hold for EndpointHold {
    fn oldest_needed<'a>(
        &'a self,
        tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Option<i64>, StoreError>> {
        Box::pin(async move {
            let oldest = sqlx::query_scalar!(
                "SELECT min(position) + 1 AS oldest FROM webhook_endpoints WHERE state = 'active'"
            )
            .fetch_one(&mut **tx)
            .await?;
            Ok(oldest)
        })
    }
}
