// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog module (layer 3, wired into `platformd`): catalogs, schemas and the objects in them, over the store
//! crate and the access checker. This first part holds the names, the trash of ([`trash`]), the Iceberg REST surface
//! of without keys ([`iceberg`]) and the storage location rules and paths of managed storage; the tables.1 are the
//! store's migration `catalog_store`. The sample data's tables and their first snapshot are [`samples`].

pub mod api;
pub mod fold_version;
pub mod iceberg;
pub mod location;
pub mod names;
pub mod paths;
pub mod samples;
pub mod trash;
pub mod volumes;

pub use fold_version::{FoldVersionError, check_fold_version};
pub use names::{
    FOLD_VERSION, FOLD_VERSION_SETTING, Name, NameError, NameLevel, name_key, reserved_catalog_name,
};
pub use trash::{
    FolderPurge, Held, HeldPurges, HeldReport, Level, Limits, PURGE_MARGIN, PurgeHook,
    PurgeRefused, Purger, Requested, Trash, TrashError, TrashPurge, Undropped, held_for_files,
    held_purges,
};
