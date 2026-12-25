// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What each backend can do, and the install's record of it when that changes: a machine whose firewall rule was
//! removed stops being one that keeps users apart, and the people who run it have to see when and why.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use krishiv_platform_api::store_cause;
use krishiv_platform_sandbox_backend::SandboxCaps;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object as AuditObject, Outcome as RecordOutcome, RecordTable,
};
use uuid::Uuid;

use super::Inner;
use super::start::CAPS_LIMIT;

/// The action of the record. The first one of a backend says where it started.
const CHANGED: &str = "sandbox.backend.capability_changed";

/// What each backend could do at the last record of it, by its kind.
#[derive(Debug, Default)]
pub(super) struct Seen(Mutex<BTreeMap<&'static str, SandboxCaps>>);

impl Seen {
    fn is(&self, kind: &str, caps: &SandboxCaps) -> bool {
        let seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.get(kind) == Some(caps)
    }

    fn set(&self, kind: &'static str, caps: SandboxCaps) {
        let mut seen = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        seen.insert(kind, caps);
    }
}

impl Inner {
    /// Asks every backend what it can do, and records what differs from the install's last record. What runs is left
    /// alone: the next start chooses by the new capabilities.
    pub(super) async fn record_backends(&self) {
        for backend in &self.parts.backends {
            let kind = backend.kind();
            let Ok(caps) = tokio::time::timeout(CAPS_LIMIT, backend.capabilities()).await else {
                tracing::warn!(backend = kind, "a backend does not say what it can do");
                continue;
            };
            if self.seen.is(kind, &caps) {
                continue;
            }
            match self.record_backend(kind, &caps).await {
                Ok(written) => {
                    self.seen.set(kind, caps);
                    if written {
                        tracing::warn!(backend = kind, "what a backend can do has changed");
                    }
                }
                // Not remembered, so the next sweep tries again.
                Err(error) => tracing::warn!(
                    backend = kind,
                    cause = %store_cause(&error),
                    "a change of what a backend can do was not recorded"
                ),
            }
        }
    }

    /// Writes the record, unless the install's last one of this backend says the same (this process has just
    /// started, or another was first). Answers whether it was written.
    async fn record_backend(&self, kind: &str, caps: &SandboxCaps) -> Result<bool, StoreError> {
        let details = details(caps);
        let details: Vec<(&str, &str)> = details.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            CHANGED,
            RecordOutcome::Allowed,
        );
        record.object = Some(AuditObject {
            kind: "sandbox_backend",
            id: Some(kind),
            name: None,
        });
        record.details = &details;
        self.parts.store.record_install_state(&record).await
    }
}

/// The capabilities as a record's details; what is not there is left out.
fn details(caps: &SandboxCaps) -> Vec<(&'static str, String)> {
    // Every field by name, so a new capability cannot be forgotten here.
    let SandboxCaps {
        image,
        isolation,
        isolation_limit,
        data_channel,
        port,
        egress,
        ingress,
        separates_customer_code,
        separation_limit,
        limits_enforced,
        max_lifetime,
    } = caps;
    let mut all = vec![
        ("isolation", isolation.to_string()),
        ("data_channel", data_channel.to_string()),
        ("port", port.to_string()),
        ("egress", egress.to_string()),
        ("ingress", ingress.to_string()),
        (
            "separates_customer_code",
            separates_customer_code.to_string(),
        ),
        ("limits_enforced", limits_enforced.to_string()),
    ];
    let there = [
        ("image", image.map(|image| image.to_string())),
        ("isolation_limit", isolation_limit.clone()),
        ("separation_limit", separation_limit.clone()),
        (
            "max_lifetime_seconds",
            max_lifetime.map(|life| life.as_secs().to_string()),
        ),
    ];
    all.extend(there.into_iter().filter_map(|(k, v)| Some((k, v?))));
    all
}
