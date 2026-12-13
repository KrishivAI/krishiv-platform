// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The resource-group document of a member (`computes.md` §8.1, §8.2): the compute's limits and its profile's
//! groups, in the shape the engine's `krishiv.workload.resourceGroups.file` takes.
//!
//! The root group holds what all of the compute's queries share: the running and the waiting ones. The engine reads
//! a query's memory limit from the leaf it runs in and from no group above it, so every leaf repeats that one.

use serde_json::{Value, json};

use crate::settings::{Limits, Profile};

/// The tag a job's statement carries to run in the small jobs' group (jobs spec §8, line 2).
pub const SMALL_JOBS_TAG: &str = "krishiv.small_jobs";

/// The two counts the engine requires, where the compute sets no limit. It is the largest count
/// `system.resource_groups` can show.
const UNLIMITED: u32 = i32::MAX.unsigned_abs();

const ROOT: &str = "root";
const QUERIES: &str = "queries";
const SMALL_JOBS: &str = "small_jobs";

/// The small jobs' cap and their share of the member's memory (jobs spec §8).
const SMALL_JOBS_CONCURRENCY: u32 = 4;
const SMALL_JOBS_MEMORY: &str = "25%";

/// The document that puts `limits` in force on a member of a compute with `profile`. `limits` holds only what is to
/// be in force: a limit that is stored and still pending is left out by the caller.
///
/// `time_limit_seconds` is not in it: the engine's groups have no time limit.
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
        group
    };
    let concurrency = limits.concurrency.unwrap_or(UNLIMITED);
    let waiting = limits.max_queued.unwrap_or(UNLIMITED);
    if profile != Profile::Sql {
        return json!({
            "rootGroups": [leaf(ROOT, concurrency, waiting)],
            "defaultGroup": ROOT,
        });
    }
    let mut small_jobs = leaf(SMALL_JOBS, SMALL_JOBS_CONCURRENCY, UNLIMITED);
    small_jobs["softMemoryLimit"] = SMALL_JOBS_MEMORY.into();
    json!({
        "rootGroups": [{
            "name": ROOT,
            "hardConcurrencyLimit": concurrency,
            "maxQueued": waiting,
            "subGroups": [leaf(QUERIES, UNLIMITED, UNLIMITED), small_jobs],
        }],
        "selectors": [{"clientTags": [SMALL_JOBS_TAG], "group": format!("{ROOT}.{SMALL_JOBS}")}],
        "defaultGroup": format!("{ROOT}.{QUERIES}"),
    })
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
    fn a_profile_without_groups_of_its_own_has_one_group_with_the_limits() {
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
                        "perQueryMemoryLimit": 1_073_741_824,
                    }],
                    "defaultGroup": "root",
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
                        },
                        {
                            "name": "small_jobs",
                            "hardConcurrencyLimit": 4,
                            "maxQueued": 2_147_483_647,
                            "perQueryMemoryLimit": 1_073_741_824,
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
    fn a_compute_without_limits_bounds_nothing() {
        let unlimited = json!({
            "rootGroups": [{
                "name": "root",
                "hardConcurrencyLimit": 2_147_483_647,
                "maxQueued": 2_147_483_647,
            }],
            "defaultGroup": "root",
        });
        assert_eq!(document(Profile::Agent, &Limits::default()), unlimited);
        // A session's time limit is not the groups' to hold.
        let time = Limits {
            time_limit_seconds: Some(600),
            ..Limits::default()
        };
        assert_eq!(document(Profile::Agent, &time), unlimited);
    }

    #[test]
    fn a_held_document_is_compared_by_content() {
        let wanted = document(Profile::Batch, &SET);
        let other_order = r#"{ "defaultGroup": "root", "rootGroups": [{"perQueryMemoryLimit": 1073741824,
            "maxQueued": 0, "hardConcurrencyLimit": 8, "name": "root"}] }"#;
        assert!(in_force(other_order, &wanted));
        assert!(in_force(&wanted.to_string(), &wanted));

        let seed = document(Profile::Batch, &Limits::default()).to_string();
        assert!(!in_force(&seed, &wanted));
        // A member without a group file answers an empty document.
        assert!(!in_force("", &wanted));
    }
}
