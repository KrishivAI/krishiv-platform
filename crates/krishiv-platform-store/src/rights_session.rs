// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The id of an engine session, which carries a mark of what its principal may do in the workspace.
//!
//! A compute's engine keeps the tables it resolved for about 30 seconds, for each principal with its groups. A
//! statement asked for after a right was taken away must not find what the engine kept from before. So the session's
//! id holds a digest of the principal's rights, and `krishiv-platform-computes` adds a group made from it
//! ([`mark`]) to the session's groups: when the rights change, the next session asks the catalog again, and as long as
//! they do not, the engine's kept tables are of use to every session of the principal.
//!
//! The digest is in the id, because the engine binds a session to its groups: every later call of the session, from any
//! copy of `platformd`, must name the same ones, and the id is what each of them has.
//!
//! **What it covers**: the workspace's permission version, which every change of a grant, a role, a tag, a membership,
//! a team's members and a principal's state raises; the principal's `event_seq` (its organization roles) and `version`;
//! and how many grants with an end, of the principal or one of its teams, have not ended (an end raises the permission
//! version only when a loop removes the row).
//!
//! **The id** is a `UUIDv8`: 48 bits of the time in milliseconds, as in a `UUIDv7`, so ids still sort by their time; then
//! 42 random bits; then the digest's 32. An id of another version has no mark: a session from before this module.

use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use uuid::{Builder, Uuid};

use crate::{Store, StoreError};

/// The rights of `$3` in workspace `$2` of organization `$1`, as numbers that change with them. It names the
/// organization and compares the ends itself, because a loop's role reads every organization's rows, ended ones too.
const RIGHTS: &str = "SELECT \
     coalesce((SELECT v.version FROM workspace_permission_versions v \
                WHERE v.org_id = $1 AND v.workspace_id = $2), 0), \
     coalesce((SELECT p.event_seq FROM principals p WHERE p.org_id = $1 AND p.id = $3), 0), \
     coalesce((SELECT p.version FROM principals p WHERE p.org_id = $1 AND p.id = $3), 0), \
     (SELECT count(*) FROM grants g \
       WHERE g.org_id = $1 AND g.workspace_id = $2 AND g.expires_at > statement_timestamp() \
         AND (g.grantee_id = $3 \
              OR g.grantee_id IN (SELECT t.team_id FROM team_members t \
                                   WHERE t.org_id = $1 AND t.principal_id = $3)))";

/// The id of a new session of `principal` in workspace `workspace` of organization `org`, with the mark of its rights
/// now.
///
/// # Errors
/// The database refused the read.
pub async fn new(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Uuid, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let id = new_in(&mut tx, org, workspace, principal).await?;
    tx.commit().await?;
    Ok(id)
}

/// [`new`] in the caller's transaction, a workspace's or a loop's.
///
/// # Errors
/// The database refused the read.
pub async fn new_in(
    tx: &mut PgConnection,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Uuid, StoreError> {
    let rights: (i64, i64, i64, i64) = sqlx::query_as(RIGHTS)
        .bind(org)
        .bind(workspace)
        .bind(principal)
        .fetch_one(tx)
        .await
        .map_err(StoreError::Database)?;
    Ok(marked(digest(workspace, rights)))
}

/// The mark in `session`'s id: eight hexadecimal digits; `None` for an id that [`new`] did not make.
#[must_use]
pub fn mark(session: Uuid) -> Option<String> {
    (session.get_version_num() == 8).then(|| {
        let [.., a, b, c, d] = *session.as_bytes();
        format!("{:08x}", u32::from_be_bytes([a, b, c, d]))
    })
}

fn digest(
    workspace: Uuid,
    (permissions, events, version, ending): (i64, i64, i64, i64),
) -> [u8; 4] {
    let mut hash = Sha256::new();
    hash.update(workspace.as_bytes());
    for number in [permissions, events, version, ending] {
        hash.update(number.to_be_bytes());
    }
    let [a, b, c, d, ..] = <[u8; 32]>::from(hash.finalize());
    [a, b, c, d]
}

/// A new id with `digest` as its last four bytes.
fn marked(digest: [u8; 4]) -> Uuid {
    let [t0, t1, t2, t3, t4, t5, ..] = *Uuid::now_v7().as_bytes();
    // A v4's version and variant bits are among the six bytes taken, and `Builder` writes this id's own over them.
    let [r0, r1, _, _, _, _, _, _, r2, r3, r4, r5, ..] = *Uuid::new_v4().as_bytes();
    let [d0, d1, d2, d3] = digest;
    Builder::from_custom_bytes([
        t0, t1, t2, t3, t4, t5, r0, r1, r2, r3, r4, r5, d0, d1, d2, d3,
    ])
    .into_uuid()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_id_carries_its_mark_and_is_new_each_time() {
        let digest = [0x00, 0xab, 0x01, 0xff];
        let (one, two) = (marked(digest), marked(digest));
        assert_ne!(one, two);
        assert_eq!(mark(one).as_deref(), Some("00ab01ff"));
        assert_eq!(mark(one), mark(two));
        assert_eq!(one.get_variant(), uuid::Variant::RFC4122);
    }

    #[test]
    fn ids_sort_by_their_time() {
        let first = marked([0xff; 4]);
        std::thread::sleep(std::time::Duration::from_millis(3));
        assert!(first < marked([0; 4]));
    }

    #[test]
    fn an_id_of_another_version_has_no_mark() {
        assert_eq!(mark(Uuid::now_v7()), None);
        assert_eq!(mark(Uuid::new_v4()), None);
        assert_eq!(mark(Uuid::nil()), None);
    }

    #[test]
    fn every_number_and_the_workspace_change_the_digest() {
        let workspace = Uuid::from_u128(7);
        let seen: std::collections::HashSet<_> = [
            digest(workspace, (1, 1, 1, 1)),
            digest(workspace, (2, 1, 1, 1)),
            digest(workspace, (1, 2, 1, 1)),
            digest(workspace, (1, 1, 2, 1)),
            digest(workspace, (1, 1, 1, 2)),
            digest(Uuid::from_u128(8), (1, 1, 1, 1)),
        ]
        .into();
        assert_eq!(seen.len(), 6);
    }
}
