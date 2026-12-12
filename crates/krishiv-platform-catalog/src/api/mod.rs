// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The catalog's platform API (`catalog.md` §10, §11; 0.2 bundle C1 "Catalog completion and UNDROP", topic T4 PR
//! CR-1, **draft**): the browse routes the console's catalog pages read and the trash's "Recently deleted",
//! `UNDROP` and purge (journey J17 "Recover and copy").
//!
//! This draft holds the shapes only: [`wire`] (the bodies) and [`routes`] (paths, verbs, audit actions,
//! documents). The handlers, the grants purge hook, `deleted_by` on the drops and the sweeper's wiring in
//! `platformd` follow on this branch; `tests/j17_recover.rs` names each journey step and is ignored until then.

pub mod routes;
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

    /// Each list of kinds a query takes is the wire enum's, less what its route never answers.
    #[test]
    fn the_kind_lists_are_the_enum() -> Result<(), serde_json::Error> {
        for kind in LOOKUP_KINDS {
            let read: SecurableKind = serde_json::from_value((*kind).into())?;
            assert_eq!(serde_json::to_value(read)?, *kind);
        }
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
