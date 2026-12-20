// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the tenancy helpers write, read back from Postgres's catalogs: the grants and policies of a table, what
//! `tenancy_apply` and `position_apply` write on a scratch table, and the pins on that output.

use std::collections::{BTreeMap, BTreeSet};

use sqlx::{Connection, Executor, PgConnection, Row};

use super::{
    APP, CROSS_ORG_QUAL, HELPER, ORG_COND, OWNER_POLICIES, POSITION_SELECT, RELAY_COLUMNS,
    RESTRICTIVE_POLICIES, WS_COND, XORG, XORG_COLUMN_GRANTS, XORG_SELECT, xorg_grants,
};

/// The helper is compared with itself on every table, so what it writes is pinned here: a helper changed back to
/// `FOR ALL`, `USING (true)` or a write grant, in a migration that also remakes every table with it, would
/// otherwise pass on all of them at once. Also: exactly one `tenancy_apply`, with the five-argument signature;
/// and every [`XORG_GRANTS`](super::XORG_GRANTS), [`XORG_COLUMN_GRANTS`], [`XORG_SELECT`], [`OWNER_POLICIES`] and [`POSITION_SELECT`]
/// entry names a tenant table that exists.
pub(super) async fn helper_pinned(
    conn: &mut PgConnection,
    helper: &BTreeMap<&'static str, Helper>,
    found: &mut Vec<String>,
) -> Result<(), sqlx::Error> {
    let roles = format!("{APP},{XORG}");
    // `tenancy_apply`'s own output only: a `+position` scratch table also carries `position_apply`'s pair and
    // grants, which the table checks compare with that function's output.
    for (kind, h) in helper.iter().filter(|(k, _)| !k.ends_with("+position")) {
        let cond = if *kind == "workspace" {
            WS_COND
        } else {
            ORG_COND
        };
        let tenancy = h.policies.iter().find(|p| p.0 == "tenancy");
        if tenancy.is_none_or(|p| p.1 != "*" || !p.2 || p.3 != roles || p.4 != cond || p.5 != cond)
        {
            found.push(format!(
                "tenancy_apply: the {kind} tenancy policy {tenancy:?} is not permissive, for all commands, TO \
                 {roles}, USING and WITH CHECK {cond}"
            ));
        }
        let cross: Policy = (
            "cross_org".to_owned(),
            "r".to_owned(),
            true,
            XORG.to_owned(),
            CROSS_ORG_QUAL.to_owned(),
            String::new(),
        );
        if h.policies.len() != 2 || !h.policies.contains(&cross) {
            found.push(format!(
                "tenancy_apply: the {kind} policies {:?} are not tenancy and a select-only cross_org with no \
                 holder set",
                h.policies
            ));
        }
        let mut want: BTreeSet<(String, String)> = ["SELECT", "INSERT", "UPDATE", "DELETE"]
            .iter()
            .map(|p| (APP.to_owned(), (*p).to_owned()))
            .collect();
        want.insert((XORG.to_owned(), "SELECT".to_owned()));
        if *kind == "workspace" {
            want.insert((XORG.to_owned(), "DELETE".to_owned()));
        }
        if h.grants != want {
            found.push(format!(
                "tenancy_apply: the {kind} grants {:?} are not {want:?}",
                h.grants
            ));
        }
    }
    let helpers = sqlx::query_scalar::<_, String>(
        "SELECT p.oid::regprocedure::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'public' AND p.proname = 'tenancy_apply' ORDER BY 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    if helpers != [HELPER] {
        found.push(format!(
            "tenancy_apply: the functions {helpers:?}, not exactly {HELPER}"
        ));
    }
    let listed: BTreeSet<&str> = xorg_grants()
        .map(|g| g.table)
        .chain(XORG_COLUMN_GRANTS.iter().map(|g| g.table))
        .chain(XORG_SELECT.iter().map(|(t, _)| *t))
        .chain(OWNER_POLICIES.iter().map(|(t, _)| *t))
        .chain(RESTRICTIVE_POLICIES.iter().map(|(t, _)| *t))
        .chain(POSITION_SELECT.iter().map(|(t, _)| *t))
        .collect();
    for table in listed {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_policy p JOIN pg_class c ON c.oid = p.polrelid \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = 'public' AND c.relname = $1 AND p.polname = 'tenancy')",
        )
        .bind(table)
        .fetch_one(&mut *conn)
        .await?;
        if !present {
            found.push(format!(
                "{table}: listed in XORG_GRANTS, XORG_COLUMN_GRANTS, XORG_SELECT, OWNER_POLICIES, RESTRICTIVE_POLICIES \
                 or POSITION_SELECT and not a tenant table"
            ));
        }
    }
    Ok(())
}

pub(super) fn pairs(list: &[(&str, &str)]) -> BTreeSet<(String, String)> {
    list.iter()
        .map(|(r, p)| ((*r).to_owned(), (*p).to_owned()))
        .collect()
}

/// Table- and column-level privileges of every role but the owner on each of `oids`; `PUBLIC` by that name.
pub(super) async fn grants(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, BTreeSet<(String, String)>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.oid::bigint AS oid, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END AS role, \
                a.privilege_type::text || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
                    AS privilege \
         FROM pg_class c, aclexplode(c.relacl) a \
         WHERE c.oid = ANY ($1::bigint[]::oid[]) AND a.grantee <> c.relowner \
         UNION ALL \
         SELECT c.oid::bigint, CASE WHEN a.grantee = 0 THEN 'PUBLIC' ELSE pg_get_userbyid(a.grantee)::text END, \
                a.privilege_type::text || ' (' || t.attname::text || ')' \
                    || CASE WHEN a.is_grantable THEN ' WITH GRANT OPTION' ELSE '' END \
         FROM pg_attribute t JOIN pg_class c ON c.oid = t.attrelid, aclexplode(t.attacl) a \
         WHERE t.attrelid = ANY ($1::bigint[]::oid[]) AND t.attacl IS NOT NULL AND a.grantee <> c.relowner",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, BTreeSet<(String, String)>> = BTreeMap::new();
    for r in &rows {
        let held = out.entry(r.try_get("oid")?).or_default();
        held.insert((r.try_get("role")?, r.try_get("privilege")?));
    }
    Ok(out)
}

/// Name, command, permissive or restrictive, roles, `USING` and `WITH CHECK`.
pub(super) type Policy = (String, String, bool, String, String, String);

/// The policies of each of `oids`, by name, as Postgres writes them.
pub(super) async fn policies(
    conn: &mut PgConnection,
    oids: &[i64],
) -> Result<BTreeMap<i64, Vec<Policy>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT polrelid::bigint AS oid, polname::text AS name, polcmd::text AS cmd, polpermissive AS permissive, \
                ARRAY(SELECT rolname::text FROM pg_roles WHERE oid = ANY (polroles) ORDER BY 1) AS roles, \
                coalesce(pg_get_expr(polqual, polrelid), '') AS qual, \
                coalesce(pg_get_expr(polwithcheck, polrelid), '') AS chk \
         FROM pg_policy WHERE polrelid = ANY ($1::bigint[]::oid[]) ORDER BY 2",
    )
    .bind(oids)
    .fetch_all(&mut *conn)
    .await?;
    let mut out: BTreeMap<i64, Vec<Policy>> = BTreeMap::new();
    for p in &rows {
        let roles: Vec<String> = p.try_get("roles")?;
        out.entry(p.try_get("oid")?).or_default().push((
            p.try_get("name")?,
            p.try_get("cmd")?,
            p.try_get("permissive")?,
            roles.join(","),
            p.try_get("qual")?,
            p.try_get("chk")?,
        ));
    }
    Ok(out)
}

/// One table's policies, with its tenancy column written as `<org>` where a policy compares it.
pub(super) fn policies_of(
    all: &BTreeMap<i64, Vec<Policy>>,
    oid: i64,
    org_col: &str,
) -> Vec<Policy> {
    let org = format!("({org_col} = ");
    all.get(&oid)
        .into_iter()
        .flatten()
        .cloned()
        .map(|mut p| {
            p.4 = p.4.replace(&org, "(<org> = ");
            p.5 = p.5.replace(&org, "(<org> = ");
            p
        })
        .collect()
}

/// A positioned table's application role may insert exactly its content columns (every column but
/// [`RELAY_COLUMNS`]), which differ per table: that set of column grants is written as one `INSERT (<content>)`, so
/// the comparison with the helper's scratch table holds. Any other set is left as it is and fails the comparison.
pub(super) async fn fold_content(
    conn: &mut PgConnection,
    oid: i64,
    grants: BTreeSet<(String, String)>,
) -> Result<BTreeSet<(String, String)>, sqlx::Error> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute WHERE attrelid = $1::bigint::oid AND attnum > 0 \
         AND NOT attisdropped ORDER BY attnum",
    )
    .bind(oid)
    .fetch_all(&mut *conn)
    .await?;
    let mut folded = grants;
    for role in [APP, XORG] {
        let content: BTreeSet<(String, String)> = columns
            .iter()
            .filter(|c| !RELAY_COLUMNS.contains(&c.as_str()))
            .map(|c| (role.to_owned(), format!("INSERT ({c})")))
            .collect();
        if content.is_subset(&folded) {
            folded = folded.difference(&content).cloned().collect();
            folded.insert((role.to_owned(), "INSERT (<content>)".to_owned()));
        }
    }
    Ok(folded)
}

/// What the helper writes for one kind of table.
#[derive(Debug)]
pub(super) struct Helper {
    pub(super) policies: Vec<Policy>,
    pub(super) grants: BTreeSet<(String, String)>,
}

/// What the helpers write for each kind, read back from four scratch tables in a rolled-back transaction: a
/// workspace and an organization table, each without and with `position_apply`. All five arguments of
/// `tenancy_apply` are passed, so a leftover overload with fewer cannot make the call ambiguous (it fails its own
/// line).
pub(super) async fn helper_output(
    conn: &mut PgConnection,
) -> Result<BTreeMap<&'static str, Helper>, sqlx::Error> {
    let mut tx = conn.begin().await?;
    tx.execute(
        "CREATE TABLE krishiv_check_ws (org_id uuid, workspace_id uuid, id uuid); \
         CREATE TABLE krishiv_check_org (org_id uuid, id uuid); \
         CREATE TABLE krishiv_check_ws_pos (org_id uuid, workspace_id uuid, id uuid, insert_order bigint, \
                                            position bigint, positioned_at timestamptz); \
         CREATE TABLE krishiv_check_org_pos (org_id uuid, id uuid, insert_order bigint, position bigint, \
                                             positioned_at timestamptz); \
         SELECT tenancy_apply('krishiv_check_ws', 'workspace', 'org_id', ARRAY['table'], NULL); \
         SELECT tenancy_apply('krishiv_check_org', 'organization', 'org_id', ARRAY['table'], NULL); \
         SELECT tenancy_apply('krishiv_check_ws_pos', 'workspace', 'org_id', ARRAY['table'], NULL), \
                position_apply('krishiv_check_ws_pos'); \
         SELECT tenancy_apply('krishiv_check_org_pos', 'organization', 'org_id', ARRAY['table'], NULL), \
                position_apply('krishiv_check_org_pos');",
    )
    .await?;
    let mut out = BTreeMap::new();
    for (kind, table) in [
        ("workspace", "krishiv_check_ws"),
        ("organization", "krishiv_check_org"),
        ("workspace+position", "krishiv_check_ws_pos"),
        ("organization+position", "krishiv_check_org_pos"),
    ] {
        let oid: i64 = sqlx::query_scalar("SELECT $1::regclass::oid::bigint")
            .bind(table)
            .fetch_one(&mut *tx)
            .await?;
        let mut grants = grants(&mut tx, &[oid])
            .await?
            .remove(&oid)
            .unwrap_or_default();
        if kind.ends_with("+position") {
            grants = fold_content(&mut tx, oid, grants).await?;
        }
        let helper = Helper {
            policies: policies_of(&policies(&mut tx, &[oid]).await?, oid, "org_id"),
            grants,
        };
        out.insert(kind, helper);
    }
    tx.rollback().await?;
    Ok(out)
}
