// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a workspace's settings ([`crate::settings`]) say about its sandboxes, as the types of the sandbox backends:
//! for whoever starts sandboxes, read together in one transaction.

use std::collections::BTreeSet;
use std::time::Duration;

use krishiv_platform_sandbox_backend::{AllowedHost, Isolation};
use krishiv_platform_store::{Store, StoreError};
use serde_json::Value;
use uuid::Uuid;

use crate::settings::default_of;

/// The most hosts `kernel_internet.hosts` takes.
const MOST_HOSTS: usize = 200;

/// The setting `sandbox.idle_limits` for sessions, in seconds: from a minute to a day.
const SESSION_IDLE: std::ops::RangeInclusive<u64> = 60..=86_400;

/// The sandbox settings of one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxSettings {
    /// `kernel_internet`: whether its sandboxes reach the internet.
    pub internet: bool,
    /// `kernel_internet.hosts`: what they reach when `internet` is off.
    pub hosts: BTreeSet<AllowedHost>,
    /// `package_hosts`: what a task that installs packages may reach, as far as the two above allow it.
    pub package_hosts: BTreeSet<AllowedHost>,
    /// `sandbox.min_isolation`: the least class, on top of the install's own.
    pub min_isolation: Option<Isolation>,
    /// `sandbox.idle_limits`: how long a session may idle.
    pub session_idle: Duration,
}

/// Why the settings cannot be read.
#[derive(Debug, thiserror::Error)]
pub enum SandboxSettingsError {
    /// The database did not answer.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The query failed.
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
    /// A stored value is not one this version writes. No default stands in for it: that could open the network.
    #[error("the setting {0} has a value this version cannot read")]
    Value(&'static str),
}

/// The hosts of `value`, `None` unless it is a list of at most 200 of them.
pub(crate) fn hosts_of(value: &Value) -> Option<BTreeSet<AllowedHost>> {
    let list = value.as_array().filter(|list| list.len() <= MOST_HOSTS)?;
    list.iter()
        .map(|host| host.as_str().and_then(AllowedHost::parse))
        .collect()
}

/// The isolation class `value` names.
pub(crate) fn isolation_of(value: &Value) -> Option<Isolation> {
    value.as_str().and_then(Isolation::parse)
}

/// The idle limit of sessions in `value`, `None` unless that is all it has.
pub(crate) fn session_idle_of(value: &Value) -> Option<Duration> {
    let limits = value.as_object().filter(|limits| limits.len() == 1)?;
    let seconds = limits.get("session")?.as_u64()?;
    SESSION_IDLE
        .contains(&seconds)
        .then(|| Duration::from_secs(seconds))
}

/// The sandbox settings of `workspace`, its defaults where it has set nothing.
///
/// # Errors
/// [`SandboxSettingsError`].
pub async fn sandbox_settings(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
) -> Result<SandboxSettings, SandboxSettingsError> {
    let mut tx = store.workspace(org, workspace).await?;
    let rows = sqlx::query!(
        "SELECT key, value FROM workspace_settings WHERE org_id = $1 AND workspace_id = $2 AND key IN \
         ('kernel_internet', 'kernel_internet.hosts', 'package_hosts', 'sandbox.min_isolation', \
          'sandbox.idle_limits')",
        org,
        workspace,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let value = |key: &'static str| {
        rows.iter()
            .find(|row| row.key == key)
            .map_or_else(
                || default_of(key),
                |row| serde_json::from_str::<Value>(&row.value).ok(),
            )
            .ok_or(SandboxSettingsError::Value(key))
    };
    let least = value("sandbox.min_isolation")?;
    Ok(SandboxSettings {
        internet: value("kernel_internet")?
            .as_bool()
            .ok_or(SandboxSettingsError::Value("kernel_internet"))?,
        hosts: hosts_of(&value("kernel_internet.hosts")?)
            .ok_or(SandboxSettingsError::Value("kernel_internet.hosts"))?,
        package_hosts: AllowedHost::list(&value("package_hosts")?)
            .map_err(|_| SandboxSettingsError::Value("package_hosts"))?,
        min_isolation: if least.is_null() {
            None
        } else {
            Some(isolation_of(&least).ok_or(SandboxSettingsError::Value("sandbox.min_isolation"))?)
        },
        session_idle: session_idle_of(&value("sandbox.idle_limits")?)
            .ok_or(SandboxSettingsError::Value("sandbox.idle_limits"))?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_list_of_hosts_is_exact_and_has_an_end() {
        assert_eq!(hosts_of(&json!([])), Some(BTreeSet::new()));
        assert_eq!(
            hosts_of(&json!(["pypi.org", "pypi.org"])),
            Some(BTreeSet::from([AllowedHost::web("pypi.org")]))
        );
        assert_eq!(hosts_of(&json!(["pypi.org", 7])), None);
        assert_eq!(hosts_of(&json!("pypi.org")), None);
        let many = |n: usize| Value::from(vec!["a.example"; n]);
        assert!(hosts_of(&many(200)).is_some());
        assert_eq!(hosts_of(&many(201)), None);
    }

    #[test]
    fn idle_limits_name_sessions_and_nothing_else() {
        assert_eq!(
            session_idle_of(&json!({"session": 86_400})),
            Some(Duration::from_secs(86_400))
        );
        for bad in [
            json!({}),
            json!(600),
            json!({"session": 86_401}),
            json!({"session": 59}),
            json!({"session": -600}),
            json!({"session": null}),
            json!({"session": 600, "app": 600}),
        ] {
            assert_eq!(session_idle_of(&bad), None, "{bad}");
        }
    }
}
