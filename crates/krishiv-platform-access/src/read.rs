// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The store read around [`decide`] and its batch form (queue row ID1-6 part 2).
//!
//! **One statement** under the workspace's tenant transaction reads the [`Subject`] (state, whether it is an
//! agent, teams, the organization admin role, membership, the roles bound to the principal or one of its teams)
//! and every grant row of the principal or one of its teams on any node of the given paths; [`decide_many`] then
//! runs [`decide`] on each path. A principal with no row is [`State::Absent`]; a workspace that is not one of the organization's
//! live ones hides every path ([`Outcome::Hidden`], no chain), whatever the subject holds.
//!
//! **Paths are the caller's** *(mine)*: the access crate depends on no other module crate, and a catalog
//! securable's path (its catalog, its schema, its owners) is the catalog's to resolve, as a compute's or a job's
//! is its module's. So the caller hands each object's [`Node`]s from the workspace down, owners included, read in
//! its own transaction; this module reads only the grant tables. `path[0]` must be the workspace being read (kind
//! [`Kind::Workspace`], id its uuid); a path that does not start there is hidden.
//!
//! **Grant rows on the wire of the table**: `grants.verb` is `USE`, `READ`, `WRITE`, `RUN`, `RUN CODE`, `CREATE`
//! or `MANAGE`, and `grants.kind` the kind word of a `CREATE` ([`Kind::word`]), empty otherwise
//! ([`Verb::columns`], [`Verb::from_columns`]). A row whose verb or kind is none of these fails the read
//! ([`StoreError::Schema`]) rather than being skipped.
//!
//! **Grants on a tag** (design `platform-id2-governed-tags.md` section 3): the same statement reads the holders'
//! `READ` rows on governed tags that a node of the paths carries, and answers each as a row on the carrying node
//! ([`HeldGrant::tag`]). A grant on `<tag>` counts for every value of the assignment, one on `<tag>=<value>` for that
//! value only; an assignment to a column gives nothing.
//!
//! **A grant's end** (`grants.expires_at`): a row past its end is not read, by the table's own policy, so no reader
//! compares it. The read answers each row's end, for the chain, and [`Read::holds_for`], the time the first of its
//! rows still lives by the database's clock, so that a kept decision does not outlive the rows it was made from.
//!
//! **The stamp** ([`Stamp`]): the same statement reads the workspace's permission version (no row reads as 0), the
//! principal's `principals.event_seq` and its `principals.version`, so a decision is known with the versions it was
//! made under. Every change of a right in the workspace raises the first; an organization role change of the
//! principal raises the second; every writer of the principal's `state` raises the third (the row's own convention,
//! `version = version + 1`). A write of a column no decision reads need not (`last_sign_in_at` does not), and the
//! coming `principal.state_changed` writer also raises every workspace's permission version (rule 4). [`stamp`]
//! reads only the three, which [`crate::cache`] compares before it serves a kept decision.

use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_store::{Store, StoreError, TenantTx};
use uuid::Uuid;

use crate::decision::{
    Decision, GrantRow, Kind, Node, Outcome, Role, State, Subject, Verb, decide,
};

impl Verb {
    /// The verb's `grants.verb` and `grants.kind` columns.
    #[must_use]
    pub const fn columns(self) -> (&'static str, &'static str) {
        match self {
            Verb::Use => ("USE", ""),
            Verb::Read => ("READ", ""),
            Verb::Write => ("WRITE", ""),
            Verb::Run => ("RUN", ""),
            Verb::RunCode => ("RUN CODE", ""),
            Verb::Create(kind) => ("CREATE", kind.word()),
            Verb::Manage => ("MANAGE", ""),
        }
    }

    /// The verb of a `grants` row's `verb` and `kind` columns; `None` for anything [`Verb::columns`] never
    /// writes.
    #[must_use]
    pub fn from_columns(verb: &str, kind: &str) -> Option<Verb> {
        let plain = match verb {
            "USE" => Verb::Use,
            "READ" => Verb::Read,
            "WRITE" => Verb::Write,
            "RUN" => Verb::Run,
            "RUN CODE" => Verb::RunCode,
            "MANAGE" => Verb::Manage,
            "CREATE" => return Kind::from_word(kind).map(Verb::Create),
            _ => return None,
        };
        kind.is_empty().then_some(plain)
    }
}

/// The versions a decision was read under: the workspace's permission version and the principal's event sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stamp {
    /// `workspace_permission_versions.version` of the workspace, 0 when it has no row.
    pub permissions: i64,
    /// `principals.event_seq` of the principal, 0 when it has no row.
    pub principal: i64,
    /// `principals.version` of the principal, 0 when it has no row: every writer of its `state` raises it
    /// (`provider_sign_in`'s activation among them; a sign-in's `last_sign_in_at` does not, and no decision reads
    /// that), so a state change that does not raise `event_seq` still changes the stamp.
    pub principal_version: i64,
}

/// One grant row of the principal or of a team of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeldGrant {
    /// The kind of the node the row sits on.
    pub kind: Kind,
    /// The node's id.
    pub id: String,
    /// The verb, with the kind for `CREATE`.
    pub verb: Verb,
    /// The principal or its team.
    pub grantee: Uuid,
    /// When the grant ends, if it does.
    pub expires_at: Option<Timestamp>,
    /// The governed tag the grant is on, when the node only carries that tag.
    pub tag: Option<Uuid>,
}

/// What one read gives: the subject, whether the workspace is live, and the grant rows by node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    /// The principal as the decision sees it.
    pub subject: Subject,
    /// The workspace is one of the organization's and is not deleted.
    pub live: bool,
    /// The grant rows of the principal or one of its teams on the nodes read.
    pub rows: Vec<HeldGrant>,
    /// How long after the read the first of `rows` ends, by the database's clock; `None` when none has an end.
    /// Nothing decided over this read may be kept longer, counted from before the read was sent.
    pub holds_for: Option<Duration>,
    /// The versions the read saw, in the same statement as the rest.
    pub stamp: Stamp,
}

/// Which children of one node a list needs to read ([`Read::children`]): never fewer than the caller sees, so a
/// list that puts this in its SQL loses nothing, and at times more, so the decision is still made for each row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Children {
    /// Every child: a right on a node above reaches all of them.
    All,
    /// Only the children with one of these ids, and those `owner` owns.
    Only {
        /// The ids the caller holds a row on, itself or through a tag, sorted, each once.
        ids: Vec<String>,
        /// The caller; `None` for an agent, which sees nothing for owning it.
        owner: Option<Uuid>,
    },
    /// No child: the caller is not active, or does not hold `USE` on every node above.
    None,
}

impl Read {
    /// Which children of kind `kind` under `parent` (a path from the workspace down) the subject can see. It asks
    /// [`Read::decide`] about a child that has no owner and no row of its own: if that one is visible, so is every
    /// other. If it is not, a child is visible only through what sits on the child itself.
    ///
    /// Only a read that holds every row of the subject ([`read_workspace`]) may be asked: one made for given paths
    /// lacks the rows on children it was not given.
    #[must_use]
    pub fn children(&self, workspace: Uuid, parent: &[Node], kind: Kind) -> Children {
        // No object has the empty id, so no row is on this node.
        let bare = Node {
            kind,
            id: String::new(),
            owner: None,
        };
        let path: Vec<Node> = parent.iter().cloned().chain([bare]).collect();
        let decision = self.decide(workspace, &path, Verb::Use);
        match decision.outcome {
            Outcome::Allowed | Outcome::Denied => return Children::All,
            Outcome::Inactive(_) => return Children::None,
            Outcome::Hidden => {}
        }
        // The chain ends at the first node that lacks its link; only the child's own may be the one missing.
        if decision.chain.len() != path.len() {
            return Children::None;
        }
        let mut ids: Vec<String> = self
            .rows
            .iter()
            .filter(|row| row.kind == kind)
            .map(|row| row.id.clone())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Children::Only {
            ids,
            // What an agent owns gives it nothing (rule 8), so those rows are not read.
            owner: (!self.subject.agent).then_some(self.subject.id),
        }
    }

    /// The decision of `verb` on `path`'s last node over this read.
    #[must_use]
    pub fn decide(&self, workspace: Uuid, path: &[Node], verb: Verb) -> Decision {
        if self.subject.state != State::Active {
            return decide(&self.subject, path, &[], verb);
        }
        let rooted = path
            .first()
            .is_some_and(|root| root.kind == Kind::Workspace && root.id == workspace.to_string());
        if !self.live || !rooted {
            return Decision {
                outcome: Outcome::Hidden,
                chain: Vec::new(),
            };
        }
        let grants: Vec<GrantRow> = path
            .iter()
            .enumerate()
            .flat_map(|(at, node)| {
                self.rows
                    .iter()
                    .filter(move |row| row.kind == node.kind && row.id == node.id)
                    .map(move |row| GrantRow {
                        at,
                        verb: row.verb,
                        grantee: row.grantee,
                        expires_at: row.expires_at,
                        tag: row.tag,
                    })
            })
            .collect();
        decide(&self.subject, path, &grants, verb)
    }
}

/// The columns of the one statement.
#[derive(sqlx::FromRow)]
struct Row {
    state: Option<String>,
    kind: Option<String>,
    teams: Vec<Uuid>,
    org_admin: bool,
    live: bool,
    member: bool,
    own_member: bool,
    role_words: Vec<String>,
    role_holders: Vec<Uuid>,
    types: Vec<String>,
    objects: Vec<String>,
    verbs: Vec<String>,
    verb_kinds: Vec<String>,
    grantees: Vec<Uuid>,
    /// Each row's end in microseconds since the epoch.
    ends: Vec<Option<i64>>,
    /// The tag each row is on, for a row the node has through a tag.
    tags: Vec<Option<Uuid>>,
    /// The microseconds to the first end from the statement's start.
    first_end_in: Option<i64>,
    permissions: i64,
    event_seq: i64,
    principal_version: i64,
}

/// The workspace's permission version, the principal's event sequence and the principal's row version (`$1` the
/// principal, `$2` the workspace), as three columns of a `SELECT`.
macro_rules! stamp_columns {
    () => {
        "coalesce((SELECT version FROM workspace_permission_versions WHERE workspace_id = $2), 0) AS permissions, \
         coalesce((SELECT event_seq FROM principals WHERE id = $1), 0) AS event_seq, \
         coalesce((SELECT version FROM principals WHERE id = $1), 0) AS principal_version"
    };
}

/// Reads `principal` in workspace `workspace` of organization `org` and its grant rows on every node of `paths`,
/// in one statement.
///
/// # Errors
/// The database refused the read; [`StoreError::Schema`] for a stored state, role, verb or kind this module does
/// not know.
pub async fn read(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
    paths: &[&[Node]],
) -> Result<Read, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let read = read_in(&mut tx, workspace, principal, paths).await?;
    tx.commit().await?;
    Ok(read)
}

/// The [`Stamp`] of `principal` in workspace `workspace` of organization `org` now, in one statement of its own.
///
/// # Errors
/// The database refused the read.
pub async fn stamp(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Stamp, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let (permissions, principal, principal_version): (i64, i64, i64) =
        sqlx::query_as(concat!("SELECT ", stamp_columns!()))
            .bind(principal)
            .bind(workspace)
            .fetch_one(&mut *tx)
            .await
            .map_err(StoreError::Database)?;
    tx.commit().await?;
    Ok(Stamp {
        permissions,
        principal,
        principal_version,
    })
}

/// Takes the workspace's permission lock in `tx`: its `workspace_permission_versions` row, made at version 0 when
/// the workspace has none. Every writer that gives or takes a right in the workspace (`grant_write`, the role
/// routes) raises or takes that row in its own transaction, so a decision read after this lock, in the same
/// transaction, sees every such change that committed before it, and none commits until `tx` ends. A route that
/// decides and then writes on that decision (section 4, "decide then write in one transaction") calls this, then
/// [`decide_many_in`], then writes.
///
/// # Errors
/// The database refused the write.
pub async fn lock_permissions(tx: &mut TenantTx, workspace: Uuid) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO workspace_permission_versions (org_id, workspace_id, version) \
         VALUES (current_setting('krishiv.org_id')::uuid, $1, 0) \
         ON CONFLICT (org_id, workspace_id) \
         DO UPDATE SET version = workspace_permission_versions.version",
    )
    .bind(workspace)
    .execute(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    Ok(())
}

/// Takes share locks in `tx` on what a decision reads about `principal` outside the workspace's permission row: its
/// `principals` row, those of its teams, and its `team_members` rows. Every writer of those (the organization role
/// routes, which raise `principals.event_seq`; a state change, a team's too; a team member's removal) takes a
/// conflicting row lock, so none commits between a decision read after this lock and the end of `tx`, and one that
/// committed before it is seen by that read. A route that decides then writes calls this with [`lock_permissions`],
/// before [`decide_many_in`]. A team member added meanwhile is not held off: it only adds a right, so the decision at
/// worst denies what a later one allows. The share lock also holds off the caller's own sign-in (`last_sign_in_at`)
/// and profile `PATCH` for the length of the deciding transaction: a short wait, never a refusal.
///
/// # Errors
/// The database refused the read.
pub async fn lock_principal(tx: &mut TenantTx, principal: Uuid) -> Result<(), StoreError> {
    sqlx::query("SELECT 1 FROM principals WHERE id = $1 FOR SHARE")
        .bind(principal)
        .execute(&mut **tx)
        .await
        .map_err(StoreError::Database)?;
    // The teams before the memberships, as a team's delete takes them.
    sqlx::query(
        "SELECT 1 FROM principals WHERE id IN (SELECT team_id FROM team_members WHERE principal_id = $1) \
         ORDER BY id FOR SHARE",
    )
    .bind(principal)
    .execute(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    sqlx::query("SELECT 1 FROM team_members WHERE principal_id = $1 FOR SHARE")
        .bind(principal)
        .execute(&mut **tx)
        .await
        .map_err(StoreError::Database)?;
    Ok(())
}

/// As [`read`], in the caller's transaction `tx` (its organization and workspace `workspace`).
///
/// # Errors
/// As [`read`].
pub async fn read_in(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    paths: &[&[Node]],
) -> Result<Read, StoreError> {
    let (kinds, ids): (Vec<&str>, Vec<&str>) = paths
        .iter()
        .flat_map(|path| path.iter())
        .map(|node| (node.kind.word(), node.id.as_str()))
        .unzip();
    read_rows(tx, workspace, principal, &kinds, &ids, false).await
}

/// Reads `principal` in workspace `workspace` of organization `org` and **every** grant row of the principal or
/// one of its teams in the workspace, in one statement (J6-E3): for a caller that does not know its paths before
/// it decides, as the Iceberg gate, whose list routes decide on objects they find while they page. [`Read::decide`]
/// then answers for any path in the workspace. The rows are the holders' only: a workspace's grants to others are
/// never read.
///
/// Every holder row is read, so a row this build does not know (an object type or a verb a later release writes)
/// fails the read with [`StoreError::Schema`], where [`read`] meets only the rows on the paths it is given: a
/// release reads what the release before it writes and no later one ("read from N, written from N+1"), so a newer
/// kind is written only once every replica reads it. The read uses the index `grants_by_grantee`.
///
/// # Errors
/// As [`read`].
pub async fn read_workspace(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Read, StoreError> {
    let mut tx = store.workspace(org, workspace).await?;
    let read = read_workspace_in(&mut tx, workspace, principal).await?;
    tx.commit().await?;
    Ok(read)
}

/// As [`read_workspace`], in the caller's transaction `tx` (its organization and workspace `workspace`).
///
/// # Errors
/// As [`read`].
pub async fn read_workspace_in(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
) -> Result<Read, StoreError> {
    read_rows(tx, workspace, principal, &[], &[], true).await
}

/// The one statement of [`read_in`] and [`read_workspace_in`]: the grant rows on the nodes `kinds`/`ids`, or every
/// grant row of the holders in the workspace when `all`.
async fn read_rows(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    kinds: &[&str],
    ids: &[&str],
    all: bool,
) -> Result<Read, StoreError> {
    let row: Row = sqlx::query_as(concat!(
        "WITH holders AS ( \
           SELECT $1::uuid AS id \
           UNION ALL SELECT team_id FROM active_teams_of($1) \
         ), \
         memberships AS (SELECT member_id FROM workspace_memberships_of($2, $1)), \
         roles AS ( \
           SELECT role, principal_id FROM role_bindings \
           WHERE workspace_id = $2 AND principal_id IN (SELECT id FROM holders) \
         ), \
         rows AS ( \
           SELECT g.id, g.object_type, g.object_id, g.verb, g.kind, g.grantee_id, g.expires_at, \
             NULL::uuid AS tag_id, NULL::uuid AS assignment \
           FROM grants g \
           WHERE g.workspace_id = $2 AND g.grantee_id IN (SELECT id FROM holders) \
             AND ($5::bool OR (g.object_type, g.object_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))) \
           UNION ALL \
           SELECT g.id, a.object_type, a.object_id, g.verb, g.kind, g.grantee_id, g.expires_at, a.tag_id, a.id \
           FROM tag_assignments a \
           JOIN grants g ON g.workspace_id = a.workspace_id AND g.object_type = 'tag' AND g.verb = 'READ' \
             AND g.object_id IN (a.tag_id::text, a.tag_id::text || '=' || a.value) \
           WHERE a.workspace_id = $2 AND a.column_name = '' AND g.grantee_id IN (SELECT id FROM holders) \
             AND ($5::bool OR (a.object_type, a.object_id) IN (SELECT * FROM unnest($3::text[], $4::text[]))) \
         ) \
         SELECT \
           (SELECT state FROM principals WHERE id = $1) AS state, \
           (SELECT kind FROM principals WHERE id = $1) AS kind, \
           coalesce((SELECT array_agg(team_id ORDER BY team_id) FROM active_teams_of($1)), '{}') \
             AS teams, \
           EXISTS (SELECT 1 FROM org_role_bindings WHERE principal_id = $1 AND role = 'org_admin') \
             AS org_admin, \
           EXISTS (SELECT 1 FROM workspaces WHERE id = $2 AND deleted_at IS NULL) AS live, \
           EXISTS (SELECT 1 FROM memberships) AS member, \
           EXISTS (SELECT 1 FROM memberships WHERE member_id = $1) AS own_member, \
           coalesce((SELECT array_agg(role ORDER BY role, principal_id) FROM roles), '{}') AS role_words, \
           coalesce((SELECT array_agg(principal_id ORDER BY role, principal_id) FROM roles), '{}') AS role_holders, \
           coalesce((SELECT array_agg(object_type ORDER BY id, assignment) FROM rows), '{}') AS types, \
           coalesce((SELECT array_agg(object_id ORDER BY id, assignment) FROM rows), '{}') AS objects, \
           coalesce((SELECT array_agg(verb ORDER BY id, assignment) FROM rows), '{}') AS verbs, \
           coalesce((SELECT array_agg(kind ORDER BY id, assignment) FROM rows), '{}') AS verb_kinds, \
           coalesce((SELECT array_agg(grantee_id ORDER BY id, assignment) FROM rows), '{}') AS grantees, \
           coalesce((SELECT array_agg((extract(epoch FROM expires_at) * 1000000)::bigint ORDER BY id, assignment) FROM rows), \
             '{}') AS ends, \
           coalesce((SELECT array_agg(tag_id ORDER BY id, assignment) FROM rows), '{}') AS tags, \
           (SELECT (extract(epoch FROM min(expires_at) - statement_timestamp()) * 1000000)::bigint FROM rows) \
             AS first_end_in, ",
        stamp_columns!()
    ))
    .bind(principal)
    .bind(workspace)
    .bind(kinds)
    .bind(ids)
    .bind(all)
    .fetch_one(&mut **tx)
    .await
    .map_err(StoreError::Database)?;
    let Row {
        state,
        kind,
        teams,
        org_admin,
        live,
        member,
        own_member,
        role_words,
        role_holders,
        types,
        objects,
        verbs,
        verb_kinds,
        grantees,
        ends,
        tags,
        first_end_in,
        permissions,
        event_seq,
        principal_version,
    } = row;
    let agent = kind.as_deref() == Some("agent");
    let person = kind.as_deref() == Some("person");
    let state = match state.as_deref() {
        None => State::Absent,
        Some("active") => State::Active,
        Some("pending") => State::Pending,
        Some("deactivated") => State::Deactivated,
        Some(other) => return Err(StoreError::Schema(format!("principal state {other:?}"))),
    };
    let mut roles = Vec::with_capacity(role_words.len());
    for (word, holder) in role_words.iter().zip(role_holders) {
        let role = match word.as_str() {
            "viewer" => Role::Viewer,
            "operator" => Role::Operator,
            "admin" => Role::Admin,
            other => return Err(StoreError::Schema(format!("workspace role {other:?}"))),
        };
        roles.push((role, holder));
    }
    let mut rows = Vec::with_capacity(types.len());
    for ((((((object_type, object_id), verb), kind), grantee), end), tag) in types
        .into_iter()
        .zip(objects)
        .zip(verbs)
        .zip(verb_kinds)
        .zip(grantees)
        .zip(ends)
        .zip(tags)
    {
        let node_kind = Kind::from_word(&object_type)
            .ok_or_else(|| StoreError::Schema(format!("grant object type {object_type:?}")))?;
        let verb = Verb::from_columns(&verb, &kind)
            .ok_or_else(|| StoreError::Schema(format!("grant verb {verb:?} kind {kind:?}")))?;
        let expires_at = end
            .map(Timestamp::from_microsecond)
            .transpose()
            .map_err(|_| StoreError::Schema("grant end out of range".to_owned()))?;
        rows.push(HeldGrant {
            kind: node_kind,
            id: object_id,
            verb,
            grantee,
            expires_at,
            tag,
        });
    }
    Ok(Read {
        subject: Subject {
            id: principal,
            state,
            teams,
            org_admin,
            member,
            own_member,
            roles,
            agent,
            person,
        },
        live,
        rows,
        holds_for: first_end_in
            .map(|micros| Duration::from_micros(u64::try_from(micros).unwrap_or_default())),
        stamp: Stamp {
            permissions,
            principal: event_seq,
            principal_version,
        },
    })
}

/// The decisions of `verb` on each path's last node for `principal`, over one [`read`] (section 4 rule 4's batch
/// form; the state step is the read's, done once).
///
/// # Errors
/// As [`read`].
pub async fn decide_many(
    store: &Store,
    org: Uuid,
    workspace: Uuid,
    principal: Uuid,
    verb: Verb,
    paths: &[&[Node]],
) -> Result<Vec<Decision>, StoreError> {
    let read = read(store, org, workspace, principal, paths).await?;
    Ok(paths
        .iter()
        .map(|path| read.decide(workspace, path, verb))
        .collect())
}

/// As [`decide_many`], in the caller's transaction `tx` (see [`lock_permissions`]).
///
/// # Errors
/// As [`read`].
pub async fn decide_many_in(
    tx: &mut TenantTx,
    workspace: Uuid,
    principal: Uuid,
    verb: Verb,
    paths: &[&[Node]],
) -> Result<Vec<Decision>, StoreError> {
    let read = read_in(tx, workspace, principal, paths).await?;
    Ok(paths
        .iter()
        .map(|path| read.decide(workspace, path, verb))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_verb_round_trips_through_its_columns() {
        let mut verbs = vec![
            Verb::Use,
            Verb::Read,
            Verb::Write,
            Verb::Run,
            Verb::RunCode,
            Verb::Manage,
        ];
        verbs.extend(Kind::ALL.map(Verb::Create));
        for verb in verbs {
            let (word, kind) = verb.columns();
            assert_eq!(Verb::from_columns(word, kind), Some(verb), "{word} {kind}");
        }
    }

    #[test]
    fn unknown_columns_are_no_verb() {
        assert_eq!(Verb::from_columns("use", ""), None);
        assert_eq!(Verb::from_columns("READ", "table"), None);
        assert_eq!(Verb::from_columns("CREATE", ""), None);
        assert_eq!(Verb::from_columns("CREATE", "nothing"), None);
        assert_eq!(Verb::from_columns("DROP", ""), None);
    }
}
