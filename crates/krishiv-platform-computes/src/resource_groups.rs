// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The resource-group document of a member: the compute's limits and its profile's
//! groups, in the shape the engine's `krishiv.workload.resourceGroups.file` takes.
//!
//! The root group holds what all of the compute's queries share: the running and the waiting ones. The engine reads
//! a query's memory limit from the leaf it runs in and from no group above it, so every leaf repeats that one.
//!
//! **One writer** (T8 RT2-c). The platform writes the whole document; nobody else does. No query runs in the root
//! group itself: everybody who is not selected otherwise runs in the leaf `root.queries`, so the agents' groups
//! (`krishiv_platform_agent::limits::with_agents`) can go below the root beside it. A member starts with
//! [`document`] of its profile and no limit (the backend's groups file); the pass then sets
//! the compute's limits in force on it with `replace_resource_groups` ([`crate::pass`], `ApplyGroups`), and again
//! after every change and on every member that replaces it.

use serde_json::{Value, json};

use crate::settings::{Limits, Profile};

/// The tag a job's statement carries to run in the small jobs' group.
pub const SMALL_JOBS_TAG: &str = "krishiv.small_jobs";

/// The two counts the engine requires, where the compute sets no limit. It is the largest count
/// `system.resource_groups` can show.
const UNLIMITED: u32 = i32::MAX.unsigned_abs();

/// The root group's name.
pub const ROOT: &str = "root";
const QUERIES: &str = "queries";
const SMALL_JOBS: &str = "small_jobs";

/// The small jobs' cap and their share of the member's memory.
const SMALL_JOBS_CONCURRENCY: u32 = 4;
const SMALL_JOBS_MEMORY: &str = "25%";

/// The document that puts `limits` in force on a member of a compute with `profile`. `limits` holds only what is to
/// be in force: a limit that is stored and still pending is left out by the caller.
///
/// `time_limit_seconds` is every leaf's `perQueryExecutionTimeLimit`, in seconds (`"600s"`): a statement that runs
/// longer is cancelled. Only an engine from 0.3 reads that key, and an older one refuses the whole document, so the
/// caller leaves the time limit out for a member whose engine is older ([`takes_time_limit`]).
#[must_use]
pub fn document(profile: Profile, limits: &Limits) -> Value {
    let leaf = |name: &str, concurrency: u32, waiting: u32| {
        let mut group = json!({
            "name": name,
            "hardConcurrencyLimit": concurrency,
            "maxQueued": waiting,
        });
        if let Some(bytes) = limits.memory_per_query_bytes {
            group["perQueryMemoryLimit"] = bytes.into();
        }
        if let Some(seconds) = limits.time_limit_seconds {
            group["perQueryExecutionTimeLimit"] = format!("{seconds}s").into();
        }
        group
    };
    let concurrency = limits.concurrency.unwrap_or(UNLIMITED);
    let waiting = limits.max_queued.unwrap_or(UNLIMITED);
    let mut below = vec![leaf(QUERIES, UNLIMITED, UNLIMITED)];
    let mut document = json!({
        "rootGroups": [{
            "name": ROOT,
            "hardConcurrencyLimit": concurrency,
            "maxQueued": waiting,
        }],
        "defaultGroup": format!("{ROOT}.{QUERIES}"),
    });
    if profile == Profile::Sql {
        let mut small_jobs = leaf(SMALL_JOBS, SMALL_JOBS_CONCURRENCY, UNLIMITED);
        small_jobs["softMemoryLimit"] = SMALL_JOBS_MEMORY.into();
        below.push(small_jobs);
        document["selectors"] =
            json!([{"clientTags": [SMALL_JOBS_TAG], "group": format!("{ROOT}.{SMALL_JOBS}")}]);
    }
    document["rootGroups"][0]["subGroups"] = below.into();
    document
}

/// Whether the members of a compute of `backend` read a groups file the platform writes, so the pass can set the
/// compute's limits on them: `local` and `docker`. A `kubernetes` member gets it with KB1-h; a `registered` compute
/// has no member.
#[must_use]
pub fn writes_groups(backend: &str) -> bool {
    matches!(backend, "local" | "docker")
}

/// The version of `document`: the SHA-256 of its text, in which `serde_json` orders every object's keys.
#[must_use]
pub fn version(document: &Value) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(document.to_string().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// What a member is to hold: its whole document, and the version of the part that holds the compute's own limits.
#[derive(Debug, Clone, PartialEq)]
pub struct MemberGroups {
    /// The document, with the agents' groups.
    pub document: Value,
    /// The [`version`] of the document without the agents' groups.
    pub limits_version: String,
}

impl MemberGroups {
    /// What the pass stamps on a member that holds the document (`compute_members.groups_version`):
    /// `<version of the document>.<limits_version>`. The second part lets a reader of the compute tell whether the
    /// member holds its limits ([`holds_limits`]) without reading any agent's.
    #[must_use]
    pub fn stamp(&self) -> String {
        format!("{}.{}", version(&self.document), self.limits_version)
    }
}

/// Whether a member stamped `groups_version` holds `in_force`, the limits in force on its compute, as far as its
/// engine takes them. False for a member with no stamp, and from a change of the limits until the pass wrote it.
#[must_use]
pub fn holds_limits(
    groups_version: Option<&str>,
    profile: Profile,
    in_force: Limits,
    engine_version: Option<&str>,
) -> bool {
    groups_version
        .and_then(|stamp| stamp.split_once('.'))
        .is_some_and(|(_, held)| {
            held == version(&document(profile, &taken(in_force, engine_version)))
        })
}

/// The part of `limits` a member on `engine_version` takes: the time limit is left out where [`takes_time_limit`]
/// says no.
fn taken(mut limits: Limits, engine_version: Option<&str>) -> Limits {
    if !takes_time_limit(engine_version) {
        limits.time_limit_seconds = None;
    }
    limits
}

/// The first engine (major, minor) whose groups take `perQueryExecutionTimeLimit` (engine #1323, 0.3.0).
const TIME_LIMIT_SINCE: (u32, u32) = (0, 3);

/// Whether a member running `engine_version` reads a statement time limit from its groups. An engine older than
/// 0.3, or one whose version is not known, refuses a document that has one.
#[must_use]
pub fn takes_time_limit(engine_version: Option<&str>) -> bool {
    engine_version
        .and_then(|v| crate::engine::Version::parse(v).ok())
        .is_some_and(|v| (v.major, v.minor) >= TIME_LIMIT_SINCE)
}

/// The document a member of compute `key` is to hold, without the agents' groups, and the compute's limits in force
/// in it: those an admin named since 0.1 (`Limits::confirmed_by`), with Auto's values ([`crate::auto::Auto::limits`]).
/// The time limit is left out for a member on `engine_version` that does not take it ([`takes_time_limit`]).
/// `None` when the compute is gone or its backend reads no groups file the platform writes ([`writes_groups`]).
///
/// # Errors
/// A stored column that does not parse, or the database.
pub async fn compute_document(
    conn: &mut sqlx::PgConnection,
    key: &crate::claims::ComputeKey,
    engine_version: Option<&str>,
) -> Result<Option<(Value, Limits)>, krishiv_platform_store::StoreError> {
    use krishiv_platform_store::StoreError;
    use sqlx::Row as _;

    let refused = |e: &dyn std::fmt::Display| StoreError::Refused(format!("computes: {e}"));
    let Some(row) = sqlx::query(
        "SELECT profile, backend, limits, limits_confirmed, mode, auto_bounds, pinned, auto_values \
         FROM computes WHERE org_id = $1 AND workspace_id = $2 AND id = $3 AND deleted_at IS NULL",
    )
    .bind(key.org_id)
    .bind(key.workspace_id)
    .bind(key.compute_id)
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let backend: String = row.try_get("backend")?;
    if !writes_groups(&backend) {
        return Ok(None);
    }
    let profile = Profile::parse(&row.try_get::<String, _>("profile")?).map_err(|e| refused(&e))?;
    let limits = Limits::from_json(&row.try_get::<Value, _>("limits")?).map_err(|e| refused(&e))?;
    let confirmed = Limits::from_json(&row.try_get::<Value, _>("limits_confirmed")?)
        .map_err(|e| refused(&e))?;
    let auto = crate::auto::Auto::from_columns(
        &row.try_get::<String, _>("mode")?,
        &row.try_get::<Value, _>("auto_bounds")?,
        &row.try_get::<Vec<String>, _>("pinned")?,
        &row.try_get::<Value, _>("auto_values")?,
    )
    .map_err(|e| refused(&e))?;
    let in_force = taken(auto.limits(limits.confirmed_by(&confirmed)), engine_version);
    Ok(Some((document(profile, &in_force), in_force)))
}

/// Whether `held`, the document a member answers, is `wanted`. The content is compared, not the etag: that depends on
/// how the engine's build orders an object's keys.
#[must_use]
pub fn in_force(held: &str, wanted: &Value) -> bool {
    serde_json::from_str::<Value>(held).is_ok_and(|held| held == *wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SET: Limits = Limits {
        concurrency: Some(8),
        memory_per_query_bytes: Some(1 << 30),
        time_limit_seconds: Some(600),
        max_queued: Some(0),
        max_queued_time_s: None,
        scan_bytes: None,
        result_bytes: None,
    };

    #[test]
    fn a_profile_without_groups_of_its_own_has_one_leaf_below_the_root() {
        for profile in [
            Profile::Notebook,
            Profile::Batch,
            Profile::Pipeline,
            Profile::Agent,
        ] {
            assert_eq!(
                document(profile, &SET),
                json!({
                    "rootGroups": [{
                        "name": "root",
                        "hardConcurrencyLimit": 8,
                        "maxQueued": 0,
                        "subGroups": [{
                            "name": "queries",
                            "hardConcurrencyLimit": 2_147_483_647,
                            "maxQueued": 2_147_483_647,
                            "perQueryMemoryLimit": 1_073_741_824,
                            "perQueryExecutionTimeLimit": "600s",
                        }],
                    }],
                    "defaultGroup": "root.queries",
                })
            );
        }
    }

    #[test]
    fn the_sql_profile_shares_the_counts_and_repeats_the_memory_limit_in_every_leaf() {
        assert_eq!(
            document(Profile::Sql, &SET),
            json!({
                "rootGroups": [{
                    "name": "root",
                    "hardConcurrencyLimit": 8,
                    "maxQueued": 0,
                    "subGroups": [
                        {
                            "name": "queries",
                            "hardConcurrencyLimit": 2_147_483_647,
                            "maxQueued": 2_147_483_647,
                            "perQueryMemoryLimit": 1_073_741_824,
                            "perQueryExecutionTimeLimit": "600s",
                        },
                        {
                            "name": "small_jobs",
                            "hardConcurrencyLimit": 4,
                            "maxQueued": 2_147_483_647,
                            "perQueryMemoryLimit": 1_073_741_824,
                            "perQueryExecutionTimeLimit": "600s",
                            "softMemoryLimit": "25%",
                        },
                    ],
                }],
                "selectors": [{"clientTags": ["krishiv.small_jobs"], "group": "root.small_jobs"}],
                "defaultGroup": "root.queries",
            })
        );
    }

    #[test]
    fn a_member_holds_the_limits_only_with_the_stamp_of_these_limits() {
        let stamp = |limits: &Limits| {
            let base = document(Profile::Sql, limits);
            let mut with_agents = base.clone();
            with_agents["selectors"] = json!([]);
            MemberGroups {
                document: with_agents,
                limits_version: version(&base),
            }
            .stamp()
        };
        let holds = |stamp: Option<&str>, limits, engine| {
            holds_limits(stamp, Profile::Sql, limits, Some(engine))
        };
        let current = stamp(&SET);
        assert!(holds(Some(&current), SET, "0.4.0"));
        assert!(!holds(None, SET, "0.4.0"));
        assert!(!holds(Some("v1"), SET, "0.4.0"), "not a stamp");
        let edited = Limits {
            max_queued: Some(1),
            ..SET
        };
        assert!(!holds(Some(&current), edited, "0.4.0"), "an older document");
        // An engine that takes no time limit holds the limits without it.
        let untimed = stamp(&Limits {
            time_limit_seconds: None,
            ..SET
        });
        assert!(holds(Some(&untimed), SET, "0.2.1"));
        assert!(!holds(Some(&untimed), SET, "0.4.0"));
    }

    #[test]
    fn a_compute_without_limits_bounds_nothing() {
        let unlimited = json!({
            "rootGroups": [{
                "name": "root",
                "hardConcurrencyLimit": 2_147_483_647,
                "maxQueued": 2_147_483_647,
                "subGroups": [{
                    "name": "queries",
                    "hardConcurrencyLimit": 2_147_483_647,
                    "maxQueued": 2_147_483_647,
                }],
            }],
            "defaultGroup": "root.queries",
        });
        assert_eq!(document(Profile::Agent, &Limits::default()), unlimited);
    }

    #[test]
    fn the_time_limit_is_in_every_leaf_for_an_engine_that_takes_it() {
        let time = Limits {
            time_limit_seconds: Some(90),
            ..Limits::default()
        };
        let held = document(Profile::Sql, &time);
        for leaf in [0, 1] {
            assert_eq!(
                held["rootGroups"][0]["subGroups"][leaf]["perQueryExecutionTimeLimit"],
                "90s"
            );
        }
        assert!(
            held["rootGroups"][0]
                .get("perQueryExecutionTimeLimit")
                .is_none()
        );
        for (v, takes) in [
            (Some("0.3.0"), true),
            (Some("0.3.0-rc.1"), true),
            (Some("1.0.2"), true),
            (Some("0.2.9"), false),
            (Some("not a version"), false),
            (None, false),
        ] {
            assert_eq!(takes_time_limit(v), takes, "{v:?}");
        }
    }

    #[test]
    fn a_held_document_is_compared_by_content() {
        let wanted = document(Profile::Batch, &SET);
        let other_order = r#"{ "defaultGroup": "root.queries", "rootGroups": [{"subGroups": [{
            "perQueryExecutionTimeLimit": "600s", "perQueryMemoryLimit": 1073741824, "maxQueued": 2147483647,
            "hardConcurrencyLimit": 2147483647, "name": "queries"}], "maxQueued": 0, "hardConcurrencyLimit": 8, "name": "root"}] }"#;
        assert!(in_force(other_order, &wanted));
        assert!(in_force(&wanted.to_string(), &wanted));

        let seed = document(Profile::Batch, &Limits::default()).to_string();
        assert!(!in_force(&seed, &wanted));
        // A member without a group file answers an empty document.
        assert!(!in_force("", &wanted));
    }

    #[test]
    fn the_version_follows_the_content_and_not_the_order_of_its_keys() {
        let wanted = document(Profile::Sql, &SET);
        let reordered: Value = serde_json::from_str(
            &serde_json::to_string(&json!({
                "defaultGroup": wanted["defaultGroup"],
                "selectors": wanted["selectors"],
                "rootGroups": wanted["rootGroups"],
            }))
            .unwrap_or_default(),
        )
        .unwrap_or_default();
        assert_eq!(version(&wanted), version(&reordered));
        assert_eq!(version(&wanted).len(), 64);
        assert_ne!(
            version(&wanted),
            version(&document(Profile::Sql, &Limits::default()))
        );
    }

    #[test]
    fn the_agents_go_below_the_root_beside_everybody_else() {
        // The agents' crate refuses a document that runs queries in the root; this one runs none there.
        let held = document(Profile::Agent, &SET);
        assert_eq!(held["defaultGroup"], "root.queries");
        assert!(held.get("selectors").is_none());
        assert!(writes_groups("local") && writes_groups("docker"));
        assert!(!writes_groups("kubernetes") && !writes_groups("registered"));
    }
}
