// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Iceberg REST surface (CT-T3a, the half without vended keys): what a client names ([`address`]), the
//! bodies ([`wire`]), the refusals ([`error`]) and the rows ([`store`]); here the config answer and the
//! conditional load's `ETag`. The routes under `/iceberg/v1/` are [`routes`], over the access checker through
//! [`gate`]; `platformd` merges them into its own router. The keys of are CT-T3b's.

pub mod address;
pub mod cap;
pub mod commit;
pub mod create_table;
pub mod empty_table;
pub mod error;
pub mod gate;
pub mod helpers;
pub mod keys;
pub mod load;
pub mod metric_views;
pub mod metrics;
pub mod named;
pub mod register;
pub mod routes;
pub mod store;
pub(crate) mod trace;
pub mod views;
pub mod wire;

use std::collections::BTreeMap;

use sha2::{Digest, Sha256};

use uuid::Uuid;

use crate::iceberg::address::Prefix;
use crate::iceberg::wire::CatalogConfig;

/// The operations served, as the config answer's `endpoints`; [`routes`] mounts exactly these.
pub const ENDPOINTS: &[&str] = &[
    "GET /v1/{prefix}/namespaces",
    "POST /v1/{prefix}/namespaces",
    "GET /v1/{prefix}/namespaces/{namespace}",
    "HEAD /v1/{prefix}/namespaces/{namespace}",
    "DELETE /v1/{prefix}/namespaces/{namespace}",
    "POST /v1/{prefix}/namespaces/{namespace}/properties",
    "GET /v1/{prefix}/namespaces/{namespace}/tables",
    "POST /v1/{prefix}/namespaces/{namespace}/tables",
    "POST /v1/{prefix}/namespaces/{namespace}/register",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "HEAD /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
    "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "DELETE /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}/metrics",
    "POST /v1/{prefix}/tables/rename",
    "GET /v1/{prefix}/namespaces/{namespace}/views",
    "POST /v1/{prefix}/namespaces/{namespace}/views",
    "GET /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "HEAD /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "POST /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "DELETE /v1/{prefix}/namespaces/{namespace}/views/{view}",
    "POST /v1/{prefix}/views/rename",
    "POST /v1/{prefix}/transactions/commit",
];

/// The part of [`ENDPOINTS`] a zero-copy branch's warehouse serves (`crate::branches`): its `getConfig` answers this
/// list, so a client never calls a route the branch does not have.
pub const BRANCH_ENDPOINTS: &[&str] = &[
    "GET /v1/{prefix}/namespaces",
    "GET /v1/{prefix}/namespaces/{namespace}",
    "HEAD /v1/{prefix}/namespaces/{namespace}",
    "GET /v1/{prefix}/namespaces/{namespace}/tables",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "HEAD /v1/{prefix}/namespaces/{namespace}/tables/{table}",
    "GET /v1/{prefix}/namespaces/{namespace}/tables/{table}/credentials",
    "POST /v1/{prefix}/namespaces/{namespace}/tables/{table}",
];

/// `GET /v1/config`'s answer for a catalog: its [`Prefix`] (rename-safe) and [`ENDPOINTS`], or
/// [`BRANCH_ENDPOINTS`] for one seen through a branch.
#[must_use]
pub fn config(prefix: Prefix) -> CatalogConfig {
    let endpoints = match prefix.branch_id {
        Some(_) => BRANCH_ENDPOINTS,
        None => ENDPOINTS,
    };
    CatalogConfig {
        defaults: BTreeMap::new(),
        overrides: BTreeMap::from([("prefix".to_owned(), prefix.encode())]),
        endpoints: endpoints.iter().map(|e| (*e).to_owned()).collect(),
    }
}

/// What a table load's `ETag` covers: any change of one ends every `304`. What the answer's key may do is not a field
/// of its own: it follows from the caller's grants, and `permission_version` moves with every change of those.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EtagInputs<'a> {
    /// The table's current metadata file.
    pub metadata_location: &'a str,
    /// The workspace's permission version: a grant change.
    pub permission_version: i64,
    /// The table's `policy_version`: a row filter or column mask change.
    pub policy_version: i64,
    /// The start of the answer's key expiry bucket (10 minutes wide), in Unix seconds; `None` for an answer
    /// without a key.
    pub key_bucket: Option<i64>,
    /// The branch the table is loaded through. With the metadata file it says which head the answer shows: a branch's
    /// base never changes, and its ref is in the file.
    pub branch_id: Option<Uuid>,
}

/// The strong `ETag` of a table load: a quoted SHA-256 of [`EtagInputs`], each field length-prefixed so no two
/// inputs share an encoding.
#[must_use]
pub fn table_etag(inputs: &EtagInputs<'_>) -> String {
    let mut hash = Sha256::new();
    hash.update(b"krishiv.iceberg.etag.v1\0");
    let location = inputs.metadata_location.as_bytes();
    hash.update((location.len() as u64).to_be_bytes());
    hash.update(location);
    hash.update(inputs.permission_version.to_be_bytes());
    hash.update(inputs.policy_version.to_be_bytes());
    match inputs.key_bucket {
        None => hash.update([0]),
        Some(bucket) => {
            hash.update([1]);
            hash.update(bucket.to_be_bytes());
        }
    }
    if let Some(branch) = inputs.branch_id {
        hash.update(branch.as_bytes());
    }
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// Whether a load answers `304` for `If-None-Match` (or a list compared weakly).
#[must_use]
pub fn not_modified(if_none_match: Option<&str>, etag: &str) -> bool {
    let Some(header) = if_none_match else {
        return false;
    };
    let weak = |tag: &str| tag.trim().trim_start_matches("W/").to_owned();
    let ours = weak(etag);
    header.trim() == "*" || header.split(',').any(|tag| weak(tag) == ours)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> EtagInputs<'static> {
        EtagInputs {
            metadata_location: "s3://b/t/metadata/00001.metadata.json",
            permission_version: 7,
            policy_version: 0,
            key_bucket: None,
            branch_id: None,
        }
    }

    #[test]
    fn a_branch_serves_reads_and_the_table_commit_only() {
        assert!(BRANCH_ENDPOINTS.iter().all(|e| ENDPOINTS.contains(e)));
        let writes: Vec<&&str> = BRANCH_ENDPOINTS
            .iter()
            .filter(|e| !e.starts_with("GET ") && !e.starts_with("HEAD "))
            .collect();
        assert_eq!(
            writes,
            [&"POST /v1/{prefix}/namespaces/{namespace}/tables/{table}"]
        );
    }

    #[test]
    fn the_config_answers_the_prefix() {
        let prefix = Prefix {
            workspace_id: Uuid::new_v4(),
            catalog_id: Uuid::new_v4(),
            branch_id: None,
        };
        let config = config(prefix);
        assert_eq!(config.overrides.get("prefix"), Some(&prefix.encode()));
        assert!(config.defaults.is_empty());
        assert!(config.endpoints.iter().all(|e| e.contains("/v1/{prefix}/")));
    }

    #[test]
    fn each_input_changes_the_etag() {
        let base = table_etag(&inputs());
        assert!(base.starts_with('"') && base.ends_with('"') && base.len() == 66);
        assert_eq!(base, table_etag(&inputs()));
        let changed = [
            EtagInputs {
                metadata_location: "s3://b/t/metadata/00002.metadata.json",
                ..inputs()
            },
            EtagInputs {
                permission_version: 8,
                ..inputs()
            },
            EtagInputs {
                policy_version: 1,
                ..inputs()
            },
            EtagInputs {
                key_bucket: Some(0),
                ..inputs()
            },
            EtagInputs {
                branch_id: Some(Uuid::nil()),
                ..inputs()
            },
        ];
        for other in changed {
            assert_ne!(table_etag(&other), base, "{other:?}");
        }
    }

    #[test]
    fn if_none_match_compares_weakly_and_takes_lists_and_star() {
        let etag = table_etag(&inputs());
        assert!(!not_modified(None, &etag));
        assert!(not_modified(Some(&etag), &etag));
        assert!(not_modified(Some(&format!("W/{etag}")), &etag));
        assert!(not_modified(Some(&format!("\"x\", {etag}")), &etag));
        assert!(not_modified(Some("*"), &etag));
        assert!(!not_modified(Some("\"x\""), &etag));
        assert!(!not_modified(Some(""), &etag));
    }
}
