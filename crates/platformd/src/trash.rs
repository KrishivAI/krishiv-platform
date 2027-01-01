// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The catalog's trash as this program composes it: every purged or hard-deleted securable loses its grants in the
//! same transaction (`catalog.md` section 5.1a). The trash is catalog's and the grants are access's, two modules that
//! never depend on each other, so the hook between them is here.

use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};

use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::purge::purge_grants;
use krishiv_platform_catalog::api::branch_routes::BranchRoutes;
use krishiv_platform_catalog::api::browse::BrowseRoutes;
use krishiv_platform_catalog::api::trash_routes::TrashRoutes;
use krishiv_platform_catalog::iceberg::commit::route::Commits;
use krishiv_platform_catalog::trash::FolderPurge;
use krishiv_platform_catalog::{Held, Level, PurgeHook, Trash, TrashPurge};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_store::{Store, StoreError};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::trash_gate::TrashGrants;

/// Deletes a purged securable's grants ([`purge_grants`]).
struct GrantsPurge;

impl PurgeHook for GrantsPurge {
    fn purged<'a>(
        &'a self,
        conn: &'a mut PgConnection,
        org_id: Uuid,
        workspace_id: Uuid,
        _level: Level,
        id: Uuid,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(purge_grants(conn, org_id, workspace_id, id))
    }
}

/// The trash every drop of this program goes through. Only [`trash_purge`] deletes files.
#[must_use]
pub fn trash() -> Trash {
    Trash::default().with_hook(Arc::new(GrantsPurge))
}

/// The purge of [`trash`], which deletes the files of a table or volume with `folders`; without it such an object
/// stays held past its time. `log` gets a line when what the purge holds is not what its last run here held, so a hold
/// is told once and again when it changes or ends, not every 15 minutes.
#[must_use]
pub fn trash_purge(
    folders: Option<Arc<dyn FolderPurge>>,
    log: impl Fn(&str) + Send + Sync + 'static,
) -> TrashPurge {
    let last = Mutex::new(Held::default());
    let trash = match folders {
        Some(folders) => trash().with_folder_purge(folders),
        None => trash(),
    };
    trash
        .with_held_report(Arc::new(move |held| {
            let mut last = last.lock().unwrap_or_else(PoisonError::into_inner);
            if *last != *held {
                log(&held_line(held));
                last.clone_from(held);
            }
        }))
        .purge_work()
}

/// One line an operator reads: ids and sizes, no names.
fn held_line(held: &Held) -> String {
    let mut line = format!(
        "{} dropped objects past their time wait for their files to be deleted",
        held.for_files
    );
    if let Some(stop) = held.stopped {
        let _ = write!(
            line,
            "; the safety stop holds {} of them, {} bytes, until `platformd purge release` allows it",
            stop.objects, stop.bytes
        );
    }
    for w in &held.workspaces {
        let _ = write!(
            line,
            "; workspace {} of organization {}: requested purges held by the safety stop, {} objects, {} bytes",
            w.workspace_id, w.org_id, w.objects, w.bytes
        );
    }
    line
}

/// The `GET /dropped`, `:undrop` and `:purge` routes over [`trash`], decided by the caller's grants.
#[must_use]
pub fn trash_routes(store: Store) -> TrashRoutes {
    TrashRoutes::new(store, trash(), Arc::new(TrashGrants))
}

/// The catalog's browse routes, decided by the caller's grants; `files` reads the tables' metadata files.
#[must_use]
pub fn browse_routes(store: Store, files: Arc<dyn Commits>) -> BrowseRoutes {
    let holds = Arc::new(RoleCheck::new(store.clone()));
    BrowseRoutes::new(store, Arc::new(TrashGrants), files)
        .with_trash(trash())
        .with_holds(holds)
}

/// The routes of zero-copy branches, decided by the caller's grants.
#[must_use]
pub fn branch_routes(store: Store) -> BranchRoutes {
    BranchRoutes::new(store, Arc::new(TrashGrants))
}

#[cfg(test)]
mod tests {
    use krishiv_platform_catalog::{HeldPurges, Stopped};

    use super::*;

    #[test]
    fn the_line_counts_the_objects_and_names_each_held_workspace() {
        let held = Held {
            for_files: 103,
            stopped: Some(Stopped {
                objects: 52,
                bytes: 9,
            }),
            workspaces: vec![HeldPurges {
                org_id: Uuid::from_u128(1),
                workspace_id: Uuid::from_u128(2),
                objects: 51,
                bytes: 7,
                oldest: 0,
            }],
        };
        assert_eq!(
            held_line(&held),
            "103 dropped objects past their time wait for their files to be deleted; the safety stop holds 52 of them, \
             9 bytes, until `platformd purge release` allows it; workspace \
             00000000-0000-0000-0000-000000000002 of organization 00000000-0000-0000-0000-000000000001: requested \
             purges held by the safety stop, 51 objects, 7 bytes"
        );
    }
}
