// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `analytics.events` organization setting (FA-1 E1). Product analytics is off unless the organization set it
//! `on`; an emitter asks here before it builds an event. The answer is held for a short time, so a request does
//! not read the database for it, and a change takes that long to take effect.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use krishiv_platform_store::Store;
use krishiv_platform_types::log::Cause;
use uuid::Uuid;

use crate::db::{database_cause, store_cause};

/// The organization setting's key. Its values are `off` (the default) and `on`.
pub const ANALYTICS_EVENTS: &str = "analytics.events";

/// How long an answer is held.
pub const ANALYTICS_SWITCH_TTL: Duration = Duration::from_secs(30);

/// Whether an organization has product analytics on.
#[derive(Debug)]
pub struct AnalyticsSwitch {
    store: Store,
    ttl: Duration,
    held: Mutex<HashMap<Uuid, (Instant, bool)>>,
}

impl AnalyticsSwitch {
    /// A switch that reads `store` and holds each answer for `ttl`.
    pub fn new(store: Store, ttl: Duration) -> Self {
        Self {
            store,
            ttl,
            held: Mutex::default(),
        }
    }

    /// Whether `org_id` has product analytics on. A setting that cannot be read is off, and is read again at the
    /// next call.
    pub async fn on(&self, org_id: Uuid) -> bool {
        let held = self.held().get(&org_id).copied();
        if let Some((read_at, on)) = held
            && read_at.elapsed() < self.ttl
        {
            return on;
        }
        match self.read(org_id).await {
            Ok(on) => {
                self.held().insert(org_id, (Instant::now(), on));
                on
            }
            Err(cause) => {
                tracing::warn!(
                    %cause,
                    "the analytics setting could not be read, so no event is made"
                );
                false
            }
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, (Instant, bool)>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn read(&self, org_id: Uuid) -> Result<bool, Cause> {
        let mut tx = self
            .store
            .organization(org_id)
            .await
            .map_err(|error| store_cause(&error))?;
        let value: Option<Option<String>> = sqlx::query_scalar(
            "SELECT value::jsonb #>> '{}' FROM org_settings WHERE org_id = $1 AND key = $2",
        )
        .bind(org_id)
        .bind(ANALYTICS_EVENTS)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|error| database_cause(&error))?;
        Ok(value.flatten().as_deref() == Some("on"))
    }
}
