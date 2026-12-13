// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Securables by id, with the path they lie on and whether they are in the trash (`catalog.md` §5.1a, §10): what
//! `platformd` builds the paths of the grants routes from. It decides nothing about the caller.

use std::collections::BTreeMap;

use jiff::Timestamp;
use krishiv_platform_store::{StoreError, TenantTx};
use uuid::Uuid;

use super::trash_gate::Step;
use super::wire::SecurableKind;

/// A securable and where it lies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Securable {
    /// The path from the catalog down to the securable itself.
    pub path: Vec<Step>,
    /// Its own name, without the names above it.
    pub name: String,
    /// The catalog of the path is a foreign one.
    pub foreign: bool,
    /// Set for a securable in the trash.
    pub in_trash: Option<InTrash>,
}

/// What the trash knows of a securable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InTrash {
    /// Who dropped it; `None` for a drop from before this was kept.
    pub by: Option<Uuid>,
}

/// Catalog, schema and object: id and owner; then the row's name, whether the catalog is foreign, whether the row
/// is in the trash, and who dropped it. The first column is the row's own id.
type Row = (
    Uuid,
    Uuid,
    Uuid,
    Option<Uuid>,
    Option<Uuid>,
    Option<Uuid>,
    String,
    bool,
    bool,
    Option<Uuid>,
);

/// The securables of kind `kind` among `ids`, by id, in one statement. Left out: an id of another kind or of no
/// row, an object a commit has not finished creating, and a row in the trash whose `purge_after` has passed at
/// `now` (nothing brings it back). A foreign catalog is a `catalog` here, with [`Securable::foreign`] set.
///
/// # Errors
/// The database refused the read.
pub async fn securables(
    tx: &mut TenantTx,
    kind: SecurableKind,
    ids: &[Uuid],
    now: Timestamp,
) -> Result<BTreeMap<Uuid, Securable>, StoreError> {
    let sql = match kind {
        SecurableKind::Catalog => {
            "SELECT c.id, c.id, c.owner_id, NULL::uuid, NULL::uuid, NULL::uuid, c.name, c.kind = 'foreign', \
                    c.deleted_at IS NOT NULL, c.deleted_by \
             FROM catalogs c WHERE c.id = ANY($1) AND $3 = 'catalog' AND (c.purge_after IS NULL \
               OR c.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond')"
        }
        SecurableKind::Schema => {
            "SELECT s.id, c.id, c.owner_id, s.id, s.owner_id, NULL::uuid, s.name, c.kind = 'foreign', \
                    s.deleted_at IS NOT NULL, s.deleted_by \
             FROM schemas s JOIN catalogs c ON c.id = s.catalog_id \
             WHERE s.id = ANY($1) AND $3 = 'schema' AND (s.purge_after IS NULL \
               OR s.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond')"
        }
        _ => {
            "SELECT o.id, c.id, c.owner_id, s.id, s.owner_id, o.owner_id, o.name, c.kind = 'foreign', \
                    o.deleted_at IS NOT NULL, o.deleted_by \
             FROM objects o JOIN schemas s ON s.id = o.schema_id JOIN catalogs c ON c.id = s.catalog_id \
             WHERE o.id = ANY($1) AND o.kind = $3 AND o.state = 'live' AND (o.purge_after IS NULL \
               OR o.purge_after > timestamptz 'epoch' + $2::bigint * interval '1 microsecond')"
        }
    };
    let rows: Vec<Row> = sqlx::query_as(sql)
        .bind(ids)
        .bind(now.as_microsecond())
        .bind(kind.word())
        .fetch_all(&mut **tx)
        .await?;
    Ok(rows
        .into_iter()
        .map(
            |(id, catalog, c_owner, schema, s_owner, o_owner, name, foreign, dropped, by)| {
                let mut path = vec![Step {
                    kind: SecurableKind::Catalog,
                    id: catalog,
                    owner: c_owner,
                }];
                if let Some((id, owner)) = schema.zip(s_owner) {
                    path.push(Step {
                        kind: SecurableKind::Schema,
                        id,
                        owner,
                    });
                }
                if let Some(owner) = o_owner {
                    path.push(Step { kind, id, owner });
                }
                let securable = Securable {
                    path,
                    name,
                    foreign,
                    in_trash: dropped.then_some(InTrash { by }),
                };
                (id, securable)
            },
        )
        .collect())
}
