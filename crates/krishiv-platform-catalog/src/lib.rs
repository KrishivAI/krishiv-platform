// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog module (layer 3, wired into `platformd`): catalogs, schemas and the objects in them, over the store
//! crate and the access checker. This first part holds the names, the trash of ([`trash`]), the Iceberg REST surface
//! of without keys ([`iceberg`]) and the storage location rules and paths of managed storage; the tables.1 are the
//! store's migration `catalog_store`. The sample data's tables and their first snapshot are [`samples`]. The record of every storage key is
//! [`vended_keys`].

pub mod api;
pub mod branches;
pub mod connections;
pub mod context;
pub mod defaults;
pub mod fold_version;
pub mod iceberg;
pub mod location;
pub mod maintenance;
pub mod names;
pub mod paths;
pub mod personal;
pub mod proposals;
pub mod quality;
pub mod quota;
pub mod result_shares;
pub mod samples;
pub mod slots;
pub mod storage;
pub mod table_loads;
pub mod trash;
pub mod vended_keys;
pub mod volumes;
pub mod workspace_names;

pub use fold_version::{FoldVersionError, check_fold_version};
pub use names::{
    FOLD_VERSION, FOLD_VERSION_SETTING, Name, NameError, NameLevel, name_key, reserved_catalog_name,
};
pub use trash::{
    FolderPurge, Held, HeldPurges, HeldReport, Level, Limits, PURGE_MARGIN, PurgeHook,
    PurgeRefused, Purged, Purger, Requested, Stopped, Trash, TrashError, TrashPurge, Undropped,
    held_for_files, held_purges,
};

use krishiv_platform_store::owned::OwnedKind;

/// The catalog's owned kinds (each module registers its owned kinds): catalogs, schemas, the objects in them
/// (`objects.kind` is the kind word), connections, storage credentials and external locations, each with its
/// `owner_id`; a change of owner raises the row's `version` like any other change (TA4.15).
/// The system's own schemas and volumes (names under [`names::RESERVED_PREFIX`]) are nobody's: never listed or moved.
pub const OWNED_KINDS: &[OwnedKind] = &[
    OwnedKind {
        table: "catalogs",
        kind: "'catalog'",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "deleted_at IS NULL",
    },
    OwnedKind {
        table: "schemas",
        kind: "'schema'",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "deleted_at IS NULL AND NOT starts_with(name, '__')",
    },
    OwnedKind {
        table: "objects",
        kind: "kind",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "deleted_at IS NULL AND NOT starts_with(name, '__')",
    },
    OwnedKind {
        table: "connections",
        kind: "'connection'",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "true",
    },
    OwnedKind {
        table: "storage_credentials",
        kind: "'storage_credential'",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "true",
    },
    OwnedKind {
        table: "external_locations",
        kind: "'external_location'",
        owner: "owner_id",
        touch: "version = version + 1, updated_at = now()",
        live: "true",
    },
];
