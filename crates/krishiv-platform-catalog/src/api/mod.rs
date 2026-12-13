// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The catalog's platform API (`catalog.md` §10, §11; 0.2 bundle C1 "Catalog completion and UNDROP", topic T4 PR
//! CR-1, **draft**): the browse routes the console's catalog pages read and the trash's "Recently deleted",
//! `UNDROP` and purge (journey J17 "Recover and copy").
//!
//! [`wire`] holds the bodies and [`routes`] the paths, verbs, audit actions and documents. [`trash_routes`] answers
//! `GET /dropped`, `:undrop` and `:purge`, asking [`trash_gate`] about the caller, and [`securable`] reads the paths the grants
//! routes decide on. The browse reads and `PATCH` have no handler yet;
//! `crates/platformd/tests/trash_routes.rs` says where each step of J17's recover half is tested.

pub mod routes;
pub mod securable;
pub mod trash_gate;
pub mod trash_routes;
pub mod wire;

use krishiv_platform_api::RouteEntry;

/// The catalog API's entries, for `platformd::entries` once their handlers are mounted.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &routes::CATALOGS,
        &routes::CATALOG,
        &routes::SCHEMAS,
        &routes::SCHEMA,
        &routes::OBJECTS,
        &routes::OBJECT,
        &routes::OBJECT_PATCH,
        &routes::LOOKUP,
        &routes::TABLE_COMMITS,
        &routes::DROPPED,
        &routes::CATALOG_UNDROP,
        &routes::SCHEMA_UNDROP,
        &routes::OBJECT_UNDROP,
        &routes::CATALOG_PURGE,
        &routes::SCHEMA_PURGE,
        &routes::OBJECT_PURGE,
    ]
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::{RouteTable, frame_entries};

    use super::entries;
    use super::routes::{DROPPED_KINDS, KINDS, LOOKUP_KINDS};
    use super::wire::SecurableKind;
    use crate::trash::HARD_KINDS;

    /// The kind after `kind` in the enum's order. The match is exhaustive, so a new value of the enum does not
    /// compile until it has its place here, and then fails the test below until [`LOOKUP_KINDS`] has it.
    const fn next(kind: SecurableKind) -> Option<SecurableKind> {
        use SecurableKind as K;
        Some(match kind {
            K::Catalog => K::Schema,
            K::Schema => K::Table,
            K::Table => K::View,
            K::View => K::MetricView,
            K::MetricView => K::MaterializedView,
            K::MaterializedView => K::StreamingTable,
            K::StreamingTable => K::Function,
            K::Function => K::Volume,
            K::Volume => K::RegisteredModel,
            K::RegisteredModel => K::Index,
            K::Index => K::Model,
            K::Model => K::McpService,
            K::McpService => K::Space,
            K::Space => K::Secret,
            K::Secret => return None,
        })
    }

    /// Every value of the enum as the wire writes it.
    fn words() -> impl Iterator<Item = String> {
        std::iter::successors(Some(SecurableKind::Catalog), |k| next(*k)).map(|k| {
            serde_json::to_value(k)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default()
        })
    }

    /// Each list of kinds a query takes is the wire enum's, less what its route never answers.
    #[test]
    fn the_kind_lists_are_the_enum() -> Result<(), serde_json::Error> {
        for (listed, word) in LOOKUP_KINDS.iter().zip(words()) {
            assert_eq!(*listed, word);
            let read: SecurableKind = serde_json::from_value(word.as_str().into())?;
            assert_eq!(serde_json::to_value(read)?, word);
            assert_eq!(read.word(), word);
            assert_eq!(SecurableKind::from_word(&word), Some(read));
        }
        assert_eq!(LOOKUP_KINDS.len(), words().count());
        let objects: Vec<&str> = LOOKUP_KINDS[2..].to_vec();
        assert_eq!(LOOKUP_KINDS[..2], ["catalog", "schema"]);
        assert_eq!(KINDS, objects);
        let soft: Vec<&str> = LOOKUP_KINDS
            .iter()
            .copied()
            .filter(|k| !HARD_KINDS.contains(k))
            .collect();
        assert_eq!(DROPPED_KINDS, soft);
        Ok(())
    }

    #[test]
    fn the_entries_make_a_route_table_with_the_frame() -> Result<(), String> {
        let mut all = frame_entries();
        all.extend(entries());
        RouteTable::new(all)
            .map(|_| ())
            .map_err(|p| format!("{p:?}"))
    }
}
