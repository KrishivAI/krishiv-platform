// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The isolation suite through the API (`tenancy.md` section 9, TN1-3): two organizations in one test database
//! (the harness makes the second, which the open edition never does), each with a workspace, an admin, a team, a
//! service principal, a grant, role bindings and a token. Every caller signs in with its own token, so the
//! organization comes from the credential as in production. Of every `GET` the platform's route table holds, the
//! other side's workspace and objects answer `404` with the body an absent id gets, and no list shows any id of
//! the other organization, while the caller's own answer shows its own (a list that answers nothing passes no
//! test). The routes are taken from [`platformd::entries`], not hand-listed: an entry this suite does not classify
//! fails [`every_get_route_is_classified`], and a route classified as not served yet fails it once this suite's
//! [`served`] lists the module that mounts it. A module with a mount list of its own (the organization's quotas and
//! workspaces) is seen only when [`served`] and [`app`] add it: the suite moves to `platformd`'s own router when it
//! has one. The pre-sign-in routes name no organization, so they are classified and not tested by side, except
//! `GET /api/v1/auth/methods`, called once with both organizations in the database.
//!
//! Each area of the platform has a file here with the classes of its routes and its own tests, so a new route changes
//! the file of its area only. The tests over the routes of several areas are here.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use krishiv_platform_access::access_request_routes::mount_access_requests;
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::capabilities::{Capabilities, mount_capabilities};
use krishiv_platform_access::certification_routes::{CertificationRoutes, mount_certifications};
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::org_grant_routes::{OrgGrantRoutes, mount_org_grants};
use krishiv_platform_access::policy_block_routes::{PolicyBlockRoutes, mount_policy_blocks};
use krishiv_platform_access::policy_routes::{TagPolicyRoutes, mount_tag_policies};
use krishiv_platform_access::role_routes::{RoleRoutes, mount_roles};
use krishiv_platform_access::shared::mount_shared;
use krishiv_platform_access::tag_assignment_routes::{TagAssignmentRoutes, mount_tag_assignments};
use krishiv_platform_access::tag_routes::{TagRoutes, mount_tags};
use krishiv_platform_access::workspace_admin::LockedManage;
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::limits::mount_limits;
use krishiv_platform_api::onboarding::mount_onboarding;
use krishiv_platform_api::operation::{ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_api::{
    ApiRouter, FrameConfig, Listener, Method, RouteEntry, RouteTable, frame_entries, operation,
};
use krishiv_platform_catalog::api::branch_routes::mount_branches;
use krishiv_platform_catalog::api::browse::mount_browse;
use krishiv_platform_catalog::api::trash_routes;
use krishiv_platform_catalog::connections::Connections;
use krishiv_platform_catalog::connections::routes::mount_connections;
use krishiv_platform_catalog::context::routes::mount_context;
use krishiv_platform_catalog::iceberg::commit::route::{CommitFacts, Commits, TableFiles};
use krishiv_platform_catalog::iceberg::commit::swap::{Committer, Recheck, TxFuture};
use krishiv_platform_catalog::iceberg::store::TableRow;
use krishiv_platform_catalog::storage::Storage;
use krishiv_platform_catalog::storage::credentials::mount_storage_credentials;
use krishiv_platform_catalog::storage::locations::mount_external_locations;
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::watch::Sizes;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::org::Edition;
use krishiv_platform_identity::routes::AuthApi;
use krishiv_platform_identity::token::{Expiry, NewRow};
use krishiv_platform_identity::{
    TokenKind, TokenScope, agent_limits, agent_routes, device, mcp_sign_in, oidc_provider_routes,
    overview, own, people_routes, routes, service_principal_routes, team_routes, token,
    workspace_member_routes,
};
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_jobs::logs::{FollowLimits, RunLogs};
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects, project_entries};
use krishiv_platform_store::TenantTx;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    OperationId, OrgId, PersonId, PlatformId, ServicePrincipalId, TeamId, TokenId, WorkspaceId,
};
use platformd::catalog_objects::with_catalog_objects;
use platformd::connection_access::{ConnectionGrants, ConnectionResolver, with_connections};
use platformd::storage_access::{
    CredentialResolver, LocationResolver, StorageGrants, with_storage,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

mod access;
mod agents;
mod catalog;
mod computes;
mod cost;
mod dashboards;
mod git;
mod identity;
mod jobs;
mod notebooks;
mod organization;
mod pipelines;
mod platform;
mod projects;
mod records;
mod sandboxes;

type TestResult = Result<(), Box<dyn Error>>;

/// What a public `GET` of the table reads, and so what isolation means for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    /// Under `/api/v1/w/{ws}/`: the other organization's workspace is absent.
    Workspace,
    /// Under `/api/v1/w/{ws}/`, an answer of figures that names no id (the workspace's health): as
    /// [`Class::Workspace`], except that the caller's own answer is not required to show an id of its own.
    WorkspaceFigures,
    /// Under `/api/v1/org/`: the caller's organization; the answer holds nothing of the other one.
    Org,
    /// `/api/v1/me` and under it, and the caller's request limits: the caller's own; the answer holds nothing of the
    /// other organization.
    Me,
    /// Before sign-in: names no organization (an install serves one; `tenancy.md` section 1), or the install's
    /// own (`/api/v1/version`).
    PreAuth,
    /// By id under `/api/v1/w/{ws}/` or `/api/v1/org/`: the other organization's object is absent, also inside the
    /// caller's own workspace.
    ById,
    /// A budget of a workspace, or its status: the other organization's is absent.
    Budget,
    /// A live securable of the catalog by id or by name: the other organization's is absent, also inside the caller's
    /// own workspace ([`catalog::the_other_organizations_securables_are_absent`]).
    Securable,
    /// An OIDC provider by id: the other organization's is absent, to a read and to a change
    /// ([`organization::the_other_organizations_oidc_providers_are_absent`]).
    Provider,
    /// A person, a team or a service principal by id, and under it: the other organization's is absent, to a read and
    /// to a change ([`organization::the_other_organizations_principals_are_absent`]).
    Principal,
    /// An agent by id, and under it: the other organization's is absent, to a read and to a change
    /// ([`agents::the_other_organizations_agents_are_absent`]).
    Agent,
    /// A pending device sign-in request by its user code: the other organization's is absent
    /// ([`identity::the_other_organizations_device_request_is_absent`]).
    Device,
    /// Files of a volume by its id: the other organization's volume is absent, in either workspace
    /// ([`catalog::the_other_organizations_volume_files_are_absent`], over `serve`'s own access check).
    VolumeFiles,
    /// What an MCP client asks for: the other organization's client or workspace is absent
    /// ([`identity::the_other_organizations_client_and_workspace_are_absent_to_a_consent`]).
    Consent,
    /// A governed tag by id: the other organization's is absent, to a read, a change and a delete
    /// ([`access::the_other_organizations_tags_are_absent`]).
    Tag,
    /// The blocks on the views of a source: the other organization's source is absent, to the list and to a release
    /// ([`access::the_other_organizations_policy_blocks_are_absent`]).
    PolicyBlocks,
    /// A job or run read: the other organization's workspace, job and run are absent
    /// ([`jobs::the_other_organizations_jobs_and_runs_are_absent`]).
    Jobs,
    /// A project read: the other organization's workspace, project and deployment are absent
    /// ([`projects::the_other_organizations_projects_are_absent`]).
    Projects,
    /// In the table, served by no module yet (its handler is another row's); the reason names the row.
    NotServed(&'static str),
    /// Served by `platformd`'s own router, but not mounted by this suite, so its tenant isolation is not tested
    /// here; the reason says what is missing.
    NotInSuite(&'static str),
}

/// The classes of the routes of each area, from its own file here. Every public `GET` of [`platformd::entries`] is
/// in one of them: adding a `GET` to the table means adding it to the `CLASSES` of its area.
const AREAS: &[&[(&str, Class)]] = &[
    access::CLASSES,
    agents::CLASSES,
    catalog::CLASSES,
    computes::CLASSES,
    cost::CLASSES,
    dashboards::CLASSES,
    git::CLASSES,
    identity::CLASSES,
    jobs::CLASSES,
    notebooks::CLASSES,
    organization::CLASSES,
    pipelines::CLASSES,
    platform::CLASSES,
    projects::CLASSES,
    records::CLASSES,
    sandboxes::CLASSES,
];

/// Every class of [`AREAS`].
fn classes() -> impl Iterator<Item = &'static (&'static str, Class)> {
    AREAS.iter().copied().flatten()
}

/// The entries this suite's router serves: the modules' own mount lists, kept in step with [`app`] by hand. A
/// module that mounts through a new list of its own is not seen until it is added here and there.
fn served() -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(routes::entries());
    entries.extend(own::entries());
    entries.extend(overview::entries());
    entries.extend(oidc_provider_routes::entries());
    entries.extend(people_routes::entries());
    entries.extend(team_routes::entries());
    entries.extend(service_principal_routes::entries());
    entries.extend(agent_routes::entries());
    entries.extend(agent_limits::entries());
    entries.extend(workspace_member_routes::entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(krishiv_platform_cost::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries.extend(krishiv_platform_catalog::context::routes::entries());
    entries.extend(krishiv_platform_catalog::connections::routes::entries());
    entries.extend(krishiv_platform_catalog::storage::entries());
    entries.extend(krishiv_platform_jobs::entries());
    entries.extend(project_entries());
    entries
}

fn public_gets() -> Vec<&'static RouteEntry> {
    platformd::entries()
        .into_iter()
        .filter(|e| e.method == Method::Get && e.listener == Listener::Public)
        .collect()
}

/// Where the registered MCP clients are answered.
const CLIENT_REDIRECT: &str = "http://127.0.0.1/callback";

/// The time the cost routes read. The seeded hours are of this day, so a month that ends during the run changes nothing.
const COST_NOW: &str = "2026-12-15T12:00:00Z";

/// One organization of the test: a workspace, an admin (workspace admin and organization admin), a team the admin
/// is in, a service principal that is a member, a session of the admin, and the admin's token.
struct Side {
    org: Uuid,
    ws: Uuid,
    admin: Uuid,
    team: Uuid,
    sp: Uuid,
    session: Uuid,
    /// A password of the admin, so `GET /api/v1/me/credentials` has a row of its own to show.
    credential: Uuid,
    /// An OIDC provider named `Entra`, so the organization's provider list shows one of its own.
    provider: Uuid,
    /// A live catalog `main`, its schema `sales` and the table `orders` in it, with one commit.
    catalog: Uuid,
    schema: Uuid,
    table: Uuid,
    /// A branch of that table.
    branch: Uuid,
    /// The side's own number, which its answers without an id are told by: the data files of the table's commit and
    /// the days its workspace keeps snapshots. The table keeps them one day more. Its workspace ran as many hours
    /// today.
    figure: i64,
    /// A connection of the workspace, and a replication slot watched on it.
    connection: Uuid,
    slot: Uuid,
    /// A test of the connection that waits.
    connection_task: Uuid,
    /// A storage credential of the workspace, and the external location on it.
    storage_credential: Uuid,
    location: Uuid,
    token: String,
    token_id: String,
    /// The user code of a pending device sign-in request of the organization.
    user_code: String,
    /// A registered MCP client of the organization.
    client: Uuid,
    /// A workspace operation and an organization operation.
    ws_op: OperationId,
    org_op: OperationId,
    /// A budget of the workspace for the team; [`world`] makes it through the API.
    budget: String,
}

impl Side {
    fn ws_id(&self) -> String {
        WorkspaceId::from_uuid(self.ws).to_string()
    }

    /// Every id of the side as an answer could show it: the UUID in both forms and the wire id's body (the part
    /// after the kind's prefix, the same for every kind).
    fn spellings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for id in [
            self.org,
            self.ws,
            self.admin,
            self.team,
            self.sp,
            self.session,
            self.credential,
            self.provider,
            self.client,
            self.catalog,
            self.schema,
            self.table,
            self.branch,
            self.connection,
            self.slot,
            self.connection_task,
            self.storage_credential,
            self.location,
        ] {
            out.push(id.hyphenated().to_string());
            out.push(id.simple().to_string());
            let wire = WorkspaceId::from_uuid(id).to_string();
            if let Some((_, body)) = wire.split_once('_') {
                out.push(body.to_owned());
            }
        }
        for id in [
            self.token_id.clone(),
            self.ws_op.to_string(),
            self.org_op.to_string(),
            self.budget.clone(),
        ] {
            if let Some((_, body)) = id.split_once('_') {
                out.push(body.to_owned());
            }
        }
        out
    }
}

struct World {
    db: TestDb,
    app: Router,
    a: Side,
    b: Side,
}

async fn exec(
    db: &TestDb,
    org: Uuid,
    ws: Option<Uuid>,
    sql: &'static str,
    binds: &[Uuid],
) -> TestResult {
    let mut tx = match ws {
        Some(ws) => db.store.workspace(org, ws).await?,
        None => db.store.organization(org).await?,
    };
    let mut query = sqlx::query(sql);
    for b in binds {
        query = query.bind(*b);
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

async fn side(db: &TestDb, name: &str) -> Result<Side, Box<dyn Error>> {
    let (org, ws, admin, team, sp, session) = (
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::new_v4(),
        Uuid::now_v7(),
    );
    let label = format!("l{}", org.simple());
    let email = format!("admin@{name}.example.com");
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, $2, $2)")
        .bind(org)
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'default', 'default', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) VALUES \
         ($1, $2, 'person', 'Admin', 'admin', $5, $5), ($1, $3, 'team', 'Team', 'team', NULL, NULL), \
         ($1, $4, 'service', 'Sp', 'sp', NULL, NULL)",
    )
    .bind(org)
    .bind(admin)
    .bind(team)
    .bind(sp)
    .bind(&email)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    exec(
        db,
        org,
        None,
        "INSERT INTO team_members (org_id, team_id, principal_id) VALUES ($1, $2, $3)",
        &[org, team, admin],
    )
    .await?;
    exec(
        db,
        org,
        None,
        "INSERT INTO org_role_bindings (org_id, principal_id, role, bound_by) VALUES ($1, $2, 'org_admin', $2)",
        &[org, admin],
    )
    .await?;
    exec(
        db,
        org,
        Some(ws),
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES \
         ($1, $2, $3, $3), ($1, $2, $4, $3)",
        &[org, ws, admin, sp],
    )
    .await?;
    exec(
        db,
        org,
        Some(ws),
        "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) VALUES \
         ($1, $2, $3, 'admin', $3), ($1, $2, $4, 'viewer', $3)",
        &[org, ws, admin, team],
    )
    .await?;
    // A catalog in the trash, so `GET .../dropped` has a row of its own to show.
    exec(
        db,
        org,
        Some(ws),
        "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by, deleted_at, \
                               purge_after, deleted_by) \
         VALUES ($1, $2, gen_random_uuid(), 'gone', 'gone', 'managed', $3, $3, now(), now() + interval '1 day', $3)",
        &[org, ws, admin],
    )
    .await?;
    let [
        catalog,
        schema,
        table,
        branch,
        connection,
        slot,
        connection_task,
        storage_credential,
        location,
    ] = std::array::from_fn(|_| Uuid::new_v4());
    for (sql, ids) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $4, 'main', 'main', 'managed', $3, $3)",
            vec![catalog],
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $4, $5, 'sales', 'sales', $3, $3)",
            vec![schema, catalog],
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                                  created_by) \
             VALUES ($1, $2, $4, $5, 'table', 'relation', 'orders', 'orders', $3, $3)",
            vec![table, schema],
        ),
        (
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, $4, 'iceberg', 's3://b/orders', true, $3)",
            vec![table],
        ),
        (
            "INSERT INTO commit_log (org_id, workspace_id, table_id, seq, metadata_location, committed_by) \
             VALUES ($1, $2, $4, 1, 'm', $3)",
            vec![table],
        ),
        (
            "INSERT INTO table_quality_state (org_id, workspace_id, table_id, base_count, late_after_at) \
             VALUES ($1, $2, $4, 1, now())",
            vec![table],
        ),
        (
            "INSERT INTO table_loads (org_id, workspace_id, table_id, first_at, last_at, commits, operations) \
             VALUES ($1, $2, $4, now(), now(), 1, ARRAY[$4::text])",
            vec![table],
        ),
        (
            "INSERT INTO alert_events (org_id, workspace_id, rule_id, rule_name, kind, fired_at, subject_kind, \
                                       subject_id, figures) \
             VALUES ($1, $2, $4::uuid::text, 'Late', 'table_late', now(), 'table', $4::uuid::text, \
                     jsonb_build_object('last_commit_at', $4::uuid::text))",
            vec![table],
        ),
        (
            "INSERT INTO table_scan_stats (org_id, workspace_id, table_id, day, scans) \
             VALUES ($1, $2, $4, current_date, 1)",
            vec![table],
        ),
        (
            "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, table_id, created_by, expires_at) \
             VALUES ($1, $2, $4, 'dev', 'dev', 'table', $5, $3, now() + interval '1 day')",
            vec![branch, table],
        ),
        // So `GET .../secrets` has a row of its own to show.
        (
            "WITH made AS (INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, \
                                                owner_id, created_by) \
                           VALUES ($1, $2, gen_random_uuid(), $4, 'secret', 'secret', 'pg', 'pg', $3, $3) \
                           RETURNING id) \
             INSERT INTO secrets (org_id, workspace_id, object_id, secret_kind, current_version, created_by) \
             SELECT $1, $2, id, 'generic', 1, $3 FROM made",
            vec![schema],
        ),
        // So `GET .../access-requests` has a row of its own to show.
        (
            "INSERT INTO access_requests (org_id, workspace_id, id, requester_id, object_type, object_id, verbs) \
             VALUES ($1, $2, gen_random_uuid(), $3, 'table', $4::text, '{SELECT}')",
            vec![table],
        ),
        (
            "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, owner_id, \
                                      database_identity, created_by) \
             VALUES ($1, $2, $4, 'shop', 'shop', 'postgres', \
                     jsonb_build_object('host', $4::text, 'database', 'shop', 'user', 'reader'), $3, \
                     'address:' || $4::text, $3)",
            vec![connection],
        ),
        (
            "INSERT INTO cdc_slots (org_id, workspace_id, id, connection_id, slot_name, origin, state, created_by) \
             VALUES ($1, $2, $4, $5, 'shop', 'watched', 'created', $3)",
            vec![slot, connection],
        ),
        (
            "INSERT INTO connection_tasks (org_id, workspace_id, id, connection_id, kind, options, slot, secret_id, \
                                           secret_version, connection_version, deadline, created_by) \
             VALUES ($1, $2, $4, $5, 'test', jsonb_build_object('host', $4::text), 'password', $4, 1, 1, \
                     now() + interval '1 day', $3)",
            vec![connection_task, connection],
        ),
        (
            "INSERT INTO storage_credentials (org_id, workspace_id, id, name, name_key, cloud, identity, owner_id, \
                                              created_by) \
             VALUES ($1, $2, $4, 'lake', 'lake', 'aws', \
                     jsonb_build_object('role_arn', 'arn:aws:iam::123456789012:role/' || $4::text), $3, $3)",
            vec![storage_credential],
        ),
        (
            "INSERT INTO external_locations (org_id, workspace_id, id, name, name_key, url, credential_id, owner_id, \
                                             created_by) \
             VALUES ($1, $2, $4, 'landing', 'landing', 's3://acme-data/' || $4::text, $5, $3, $3)",
            vec![location, storage_credential],
        ),
        (
            "INSERT INTO certifications (org_id, workspace_id, object_type, object_id, status, note, certified_by) \
             VALUES ($1, $2, 'table', $4::text, 'certified', 'checked', $3)",
            vec![table],
        ),
    ] {
        let mut binds = vec![org, ws, admin];
        binds.extend(ids);
        exec(db, org, Some(ws), sql, &binds).await?;
    }
    let figure = if name == "alpha" { 111 } else { 222 };
    let mut tx = db.store.workspace(org, ws).await?;
    sqlx::query(
        "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version, \
                                         operation, total_data_files) \
         VALUES ($1, $2, $3, 1, 1, 2, $3::text, $4)",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .bind(figure)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO maintenance_policies (org_id, workspace_id, id, object_id, object_kind, expiry_keep_days) \
         VALUES ($1, $2, gen_random_uuid(), NULL, NULL, $4), ($1, $2, gen_random_uuid(), $3, 'table', $4 + 1)",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .bind(i32::try_from(figure)?)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO maintenance_runs (org_id, workspace_id, id, table_id, kind, not_before) \
         VALUES ($1, $2, gen_random_uuid(), $3, 'expiry', now())",
    )
    .bind(org)
    .bind(ws)
    .bind(table)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO usage_day_sums (org_id, workspace_id, dimension, value, day, compute_size, size_cores, \
                                     quantity_us, final_us) \
         VALUES ($1, $2, 'workspace', '', ($4::timestamptz AT TIME ZONE 'UTC')::date, 'small', 4, $3, $3)",
    )
    .bind(org)
    .bind(ws)
    .bind(figure * 3_600_000_000)
    .bind(COST_NOW)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // A live session of the admin, so `GET /api/v1/me/sessions` has a row of its own to show.
    exec(
        db,
        org,
        None,
        "INSERT INTO sessions (org_id, id, hash, principal_id, expires_at) \
         VALUES ($1, $2, decode(md5($2::text), 'hex'), $3, now() + interval '1 hour')",
        &[org, session, admin],
    )
    .await?;
    let credential = Uuid::new_v4();
    exec(
        db,
        org,
        None,
        "INSERT INTO credentials (org_id, id, principal_id, kind, secret) VALUES ($1, $2, $3, 'password', '\\x00')",
        &[org, credential, admin],
    )
    .await?;
    exec(
        db,
        org,
        None,
        "INSERT INTO notices (org_id, id, principal_id, kind, subject_kind, subject_id) \
         VALUES ($1, gen_random_uuid(), $3, 'credential.enrolled', 'credential', $2::uuid::text)",
        &[org, credential, admin],
    )
    .await?;
    let provider = Uuid::new_v4();
    exec(
        db,
        org,
        None,
        "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
         VALUES ($1, $2, 'Entra', 'https://entra-' || $2::text || '.example.com', 'krishiv', 'env:OIDC')",
        &[org, provider],
    )
    .await?;
    let mut tx = db.store.organization(org).await?;
    let made = token::create(
        &mut tx,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: admin,
            name: "isolation",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await?
    .map_err(|r| format!("the token is made: {r:?}"))?;
    let device = device::start(&mut tx, org, "isolation", None).await?;
    let client = mcp_sign_in::register(
        &mut tx,
        org,
        "isolation",
        &[CLIENT_REDIRECT.to_owned()],
        None,
    )
    .await?
    .ok_or("the client is registered")?
    .id;
    tx.commit().await?;
    let mut ops = Vec::new();
    for scope in [Scope::Workspace(ws), Scope::Organization] {
        let mut tx = match scope {
            Scope::Workspace(ws) => db.store.workspace(org, ws).await?,
            Scope::Organization => db.store.organization(org).await?,
        };
        let op = operation::create(
            &mut tx,
            org,
            scope,
            "test.isolation",
            ResourceRef::of(OrgId::from_uuid(org)),
            admin,
        )
        .await?;
        tx.commit().await?;
        ops.push(op.id);
    }
    Ok(Side {
        org,
        ws,
        admin,
        team,
        sp,
        session,
        credential,
        provider,
        catalog,
        schema,
        table,
        branch,
        figure,
        connection,
        slot,
        connection_task,
        storage_credential,
        location,
        token: made.text.expose().to_owned(),
        token_id: made.id.to_string(),
        user_code: device.user_code.expose().to_owned(),
        client,
        ws_op: ops[0],
        org_op: ops[1],
        budget: String::new(),
    })
}

/// No table of this suite has a metadata file, so the browse routes ask for none.
struct NoFiles;

impl Commits for NoFiles {
    fn recheck(&self, _: Uuid, _: &Committer) -> Arc<dyn Recheck> {
        unreachable!("nothing is committed")
    }
    fn facts<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: &'a Committer,
        _: &'a TableRow,
    ) -> TxFuture<'a, CommitFacts> {
        unreachable!("nothing is committed")
    }
    fn files(&self, _: Uuid, _: &Committer, _: &TableRow) -> Arc<dyn TableFiles> {
        unreachable!("no table has a file")
    }
    fn managed_root(&self, _: Uuid, _: Uuid) -> String {
        unreachable!("no table is made")
    }
}

fn app(db: &TestDb) -> Result<Router, Box<dyn Error>> {
    let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0")
        .with_workspace_admin(Arc::new(LockedManage));
    let table = RouteTable::new(served()).map_err(|p| format!("the table is valid: {p:?}"))?;
    let check = DecisionCheck::new(db.store.clone(), Arc::new(Cache::default()))
        .with("connection", Arc::new(ConnectionResolver))
        .with("storage_credential", Arc::new(CredentialResolver))
        .with("external_location", Arc::new(LocationResolver));
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(check))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let router = mount_operations(router, &Operations::new(db.store.clone()))?;
    // The health page with no part: `unavailable`, `200` for the caller's own workspace.
    let router = mount_health(router, &Health::new(db.store.clone()))?;
    let router = mount_onboarding(router, &db.store)?;
    let router = mount_limits(router)?;
    let router = mount_home(router, &Home::new(db.store.clone()))?
        .mount_version()?
        .mount_audit_actions()?
        .mount_product_events()?;
    let router = oidc_provider_routes::mount(own::mount(routes::mount(router)?)?)?;
    let router = people_routes::mount(router)?;
    let router = team_routes::mount(router)?;
    let router = service_principal_routes::mount(router)?;
    let router = agent_limits::mount(agent_routes::mount(router)?)?;
    let router = overview::mount(
        router,
        overview::Install {
            edition: Edition::Open,
            version: "0.2.0".to_owned(),
            health: None,
        },
    )?;
    let router = workspace_member_routes::mount(router)?;
    let grants = with_storage(with_connections(with_catalog_objects(GrantRoutes::new(
        db.store.clone(),
    ))));
    let router = mount_shared(
        mount_explain(mount_grants(router, &grants)?, &grants)?,
        &grants,
    )?;
    let router = mount_roles(router, &RoleRoutes::new(db.store.clone()))?;
    let router = mount_access_requests(router, &grants)?;
    let router = mount_tags(router, &TagRoutes::new(db.store.clone()))?;
    let assignments = TagAssignmentRoutes::new(TagRoutes::new(db.store.clone()), grants.clone());
    let router = mount_tag_assignments(router, &assignments)?;
    let router = mount_policy_blocks(router, &PolicyBlockRoutes::new(assignments))?;
    let router = mount_tag_policies(
        router,
        &TagPolicyRoutes::new(TagRoutes::new(db.store.clone())),
    )?;
    let router = mount_certifications(
        router,
        &CertificationRoutes::new(TagRoutes::new(db.store.clone()), grants.clone()),
    )?;
    let router = mount_org_grants(router, &OrgGrantRoutes::new(db.store.clone()))?;
    // No pages: who sees the workspace is asked before any page is.
    let capabilities = Capabilities::new(Arc::new(RoleCheck::new(db.store.clone())), &[], &[]);
    let router = mount_capabilities(router, &capabilities)?;
    let usage = Usage::new(
        db.store.clone(),
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(db.store.clone())),
    );
    let router = mount_usage(router, &usage)?;
    let budgets = Budgets::new(
        db.store.clone(),
        Arc::new(ManualClock::at(COST_NOW.parse()?)),
        Arc::new(RoleCheck::new(db.store.clone())),
        Sizes {
            cores: [("small".to_owned(), 4)].into(),
            // One unit an hour: a side's cost is the hours it is seeded with.
            rates: [("small".to_owned(), 1)].into(),
            steps: Vec::new(),
        },
    );
    let router = krishiv_platform_cost::mount(router, &budgets)?;
    let router =
        trash_routes::mount_trash(router, &platformd::trash::trash_routes(db.store.clone()))?;
    let browse = platformd::trash::browse_routes(db.store.clone(), Arc::new(NoFiles));
    let router = mount_browse(router, &browse)?;
    let router = mount_branches(router, &platformd::trash::branch_routes(db.store.clone()))?;
    let router = mount_context(router, &platformd::context_items(db.store.clone()))?;
    let connections = Connections::new(db.store.clone(), Arc::new(ConnectionGrants));
    let router = mount_connections(router, &connections)?;
    let storage = Storage::new(db.store.clone(), Arc::new(StorageGrants), None);
    let router = mount_storage_credentials(router, &storage)?;
    let router = mount_external_locations(router, &storage)?;
    let jobs = Jobs::new(
        db.store.clone(),
        Arc::new(RoleCheck::new(db.store.clone())),
        Arc::new(Metrics::new()),
    );
    let router = krishiv_platform_jobs::mount(
        router,
        &jobs,
        &RunLogs::new(
            jobs.clone(),
            Some(Arc::new(jobs::HolderLogs)),
            FollowLimits::default(),
        ),
    )?;
    let projects = Projects::new(
        db.store.clone(),
        Arc::new(RoleCheck::new(db.store.clone())),
        Limits::default(),
    );
    let router = mount_projects(router, &projects)?;
    Ok(router.finish(api, FrameConfig::default())?)
}

async fn world() -> Result<World, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let a = side(&db, "alpha").await?;
    let b = side(&db, "beta").await?;
    let app = app(&db)?;
    let mut w = World { db, app, a, b };
    // Grants in each, through the API, so the lists have rows of their own to show: on the workspace to the
    // service principal (`shared` `by_me`) and to the admin's team (`with_me`), and on the team to the service
    // principal (the organization's grants). And an agent, in the organization's list and the workspace's.
    for s in [&w.a, &w.b] {
        let sp = ServicePrincipalId::from_uuid(s.sp).to_string();
        let team = TeamId::from_uuid(s.team).to_string();
        let calls = [
            (
                format!("/api/v1/w/{}/grants", s.ws_id()),
                json!({
                    "object": format!("workspace/{}", s.ws_id()), "grantee": sp, "verbs": ["USE"],
                }),
            ),
            (
                format!("/api/v1/w/{}/grants", s.ws_id()),
                json!({
                    "object": format!("workspace/{}", s.ws_id()), "grantee": team, "verbs": ["USE"],
                }),
            ),
            (
                "/api/v1/org/grants".to_owned(),
                json!({
                    "object": format!("team/{team}"), "grantee": sp, "verbs": ["MANAGE"],
                }),
            ),
        ];
        for (uri, body) in calls {
            let (status, answer) = w.send(s, "POST", &uri, Some(body)).await?;
            assert_eq!(status, StatusCode::OK, "POST {uri}: {answer}");
        }
        w.agent(s, "Analyst").await?;
        // A declared cost tag key whose description holds the organization's id.
        let keys = json!({ "keys": [{ "key": "project", "description": s.org.to_string() }] });
        let (status, answer) = w
            .send(s, "PUT", "/api/v1/org/cost-tags", Some(keys))
            .await?;
        assert_eq!(status, StatusCode::OK, "PUT cost tags: {answer}");
        // A context item has no id in its answer but its own, so its source names the workspace it belongs to.
        let uri = format!("/api/v1/w/{}/context", s.ws_id());
        let term = json!({
            "name": "Churn",
            "source": format!("the handbook of {}", s.ws_id()),
            "published": true,
            "document": {"kind": "term", "definition": "Customers who left in the month."},
        });
        let (status, answer) = w.send(s, "POST", &uri, Some(term)).await?;
        assert_eq!(status, StatusCode::CREATED, "POST {uri}: {answer}");
    }
    let budgets = [w.team_budget(&w.a).await?, w.team_budget(&w.b).await?];
    [w.a.budget, w.b.budget] = budgets;
    Ok(w)
}

impl World {
    /// An agent of the side, owned by its admin and admitted to its workspace; its id.
    async fn agent(&self, side: &Side, name: &str) -> Result<String, Box<dyn Error>> {
        let owner = json!({"kind": "person", "id": PersonId::from_uuid(side.admin).to_string()});
        let body = json!({"name": name, "owner": owner, "purpose": "Answers."});
        let (status, made) = self
            .send(side, "POST", "/api/v1/org/agents", Some(body))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        let id = made["id"].as_str().ok_or("an id")?.to_owned();
        let admit = format!("/api/v1/w/{}/agents", side.ws_id());
        let (status, admitted) = self
            .send(side, "POST", &admit, Some(json!({"agent": id})))
            .await?;
        assert_eq!(status, StatusCode::CREATED, "{admitted}");
        Ok(id)
    }

    /// Makes a budget for the side's team and answers its id.
    async fn team_budget(&self, of: &Side) -> Result<String, Box<dyn Error>> {
        let uri = format!("/api/v1/w/{}/budgets", of.ws_id());
        let team = TeamId::from_uuid(of.team).to_string();
        let body = json!({
            "name": "team", "scope": { "kind": "team", "id": team }, "unit": "core_hours", "amount": 100,
        });
        let (status, answer) = self.send(of, "POST", &uri, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "POST {uri}: {answer}");
        Ok(answer["id"].as_str().ok_or("a budget id")?.to_owned())
    }

    async fn send(
        &self,
        who: &Side,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value), Box<dyn Error>> {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::AUTHORIZATION, format!("Bearer {}", who.token))
            .header("Idempotency-Key", Uuid::new_v4().to_string());
        let versioned = [
            "/connections/",
            "/storage-credentials/",
            "/external-locations/",
        ];
        if versioned.iter().any(|p| uri.contains(p)) && method != "GET" {
            request = request.header(header::IF_MATCH, "\"1\"");
        }
        let body = match body {
            Some(b) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(b.to_string())
            }
            None => Body::empty(),
        };
        let response = self.app.clone().oneshot(request.body(body)?).await?;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 1 << 20).await?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)?
        };
        Ok((status, value))
    }

    fn pairs(&self) -> [(&Side, &Side); 2] {
        [(&self.a, &self.b), (&self.b, &self.a)]
    }
}

/// The parts of an error body that do not vary per call (the support id does).
fn error_shape(body: &Value) -> Value {
    let mut body = body.clone();
    strip(&mut body);
    body
}

fn strip(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.retain(|k, _| !k.contains("support") && k != "trace_id");
            map.values_mut().for_each(strip);
        }
        Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

/// The other side's ids an answer shows.
fn leaks(answer: &Value, other: &Side) -> Vec<String> {
    let text = answer.to_string();
    other
        .spellings()
        .into_iter()
        .filter(|s| text.contains(s.as_str()))
        .collect()
}

/// A `/w/{ws}/` `GET`'s queries: the parameters it needs besides the workspace, one per statement it runs.
fn workspace_queries(path: &str, ws: &str) -> Vec<String> {
    match path {
        "/api/v1/w/{ws}/grants" => vec![format!("?object=workspace/{ws}")],
        "/api/v1/w/{ws}/shared" => vec![
            "?direction=by_me".to_owned(),
            "?direction=with_me".to_owned(),
        ],
        // Both sides have an admin of the same name, so the other one would match too.
        "/api/v1/w/{ws}/principals" => vec![
            "?q=admin".to_owned(),
            "?q=admin&scope=organization".to_owned(),
            "?q=sp&kind=service_principal".to_owned(),
        ],
        _ => vec![String::new()],
    }
}

/// The routes whose answer names no object at all, so it cannot show one of the caller's own: the capabilities are
/// kinds, pages and verbs.
const NAMES_NO_OBJECT: &[&str] = &[
    "/api/v1/w/{ws}/me/capabilities",
    // The settings are numbers and flags, each with where it comes from.
    "/api/v1/w/{ws}/maintenance",
    "/api/v1/w/{ws}/tables/{id}/maintenance",
    // The grades and figures of the table the path names.
    "/api/v1/w/{ws}/tables/{id}/health",
    // The world makes no tag: the list is empty.
    "/api/v1/w/{ws}/tags",
    // The world sets no default compute: the settings name no object.
    "/api/v1/w/{ws}/settings/agents",
];

/// An answer of [`NAMES_NO_OBJECT`] shows no id of the other side, and the caller's own number where it has one.
fn assert_own_figures(path: &str, answer: &Value, me: &Side, other: &Side, what: &str) {
    assert!(leaks(answer, other).is_empty(), "{what}: {answer}");
    let shown = match path {
        "/api/v1/w/{ws}/maintenance" => {
            let days = &answer["snapshot_expiry"]["keep_days"];
            vec![(&days["value"], me.figure)]
        }
        "/api/v1/w/{ws}/tables/{id}/maintenance" => {
            let days = &answer["snapshot_expiry"]["keep_days"];
            vec![
                (&days["value"], me.figure + 1),
                (&days["inherited"], me.figure),
            ]
        }
        "/api/v1/w/{ws}/tables/{id}/health" => vec![(&answer["data_files"], me.figure)],
        "/api/v1/w/{ws}/usage/forecast" => vec![(&answer["spent"], me.figure)],
        _ => Vec::new(),
    };
    for (number, own) in shown {
        assert_eq!(number, &json!(own), "{what}: {answer}");
    }
}

/// The other side's ids the answer shows are none, and the caller's own ids it shows are some.
fn assert_own_only(answer: &Value, me: &Side, other: &Side, what: &str) {
    assert!(leaks(answer, other).is_empty(), "{what}: {answer}");
    assert!(
        !leaks(answer, me).is_empty(),
        "{what} shows nothing of its own: {answer}"
    );
}

#[test]
fn every_get_route_is_classified() {
    let served = served();
    let mut problems = Vec::new();
    for entry in public_gets() {
        if classes().filter(|(path, _)| *path == entry.path).count() > 1 {
            problems.push(format!("GET {} is in CLASSES twice", entry.path));
        }
        match classes().find(|(path, _)| *path == entry.path) {
            None => problems.push(format!("GET {} has no class in CLASSES", entry.path)),
            Some((_, Class::NotServed(row) | Class::NotInSuite(row)))
                if served.iter().any(|s| std::ptr::eq(*s, entry)) =>
            {
                problems.push(format!(
                    "GET {} is served now ({row}): classify it and test it",
                    entry.path
                ));
            }
            Some(_) => {}
        }
    }
    for (path, _) in classes() {
        if !public_gets().iter().any(|e| e.path == *path) {
            problems.push(format!(
                "CLASSES lists {path}, which the table has no GET of"
            ));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// Every workspace `GET` with the other organization's workspace answers as an absent workspace does, both ways;
/// with its own workspace it answers `200` and shows nothing of the other side.
#[tokio::test]
async fn the_other_organizations_workspace_is_absent() -> TestResult {
    let w = world().await?;
    let absent = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    let mut figures = 0;
    for entry in public_gets() {
        let class = classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c);
        match class {
            Some(Class::Workspace) => tested += 1,
            Some(Class::WorkspaceFigures) => figures += 1,
            _ => continue,
        }
        for (me, other) in w.pairs() {
            for i in 0..workspace_queries(entry.path, "").len() {
                let uri = |ws: &str| {
                    format!(
                        "{}{}",
                        entry.path.replace("{ws}", ws).replace("{kind}", "postgres"),
                        workspace_queries(entry.path, ws)[i]
                    )
                };
                let (status, own) = w.send(me, "GET", &uri(&me.ws_id()), None).await?;
                assert_eq!(
                    status,
                    StatusCode::OK,
                    "GET {} own: {own}",
                    uri(&me.ws_id())
                );
                let what = format!("GET {} own", uri(&me.ws_id()));
                if class == Some(Class::WorkspaceFigures) || NAMES_NO_OBJECT.contains(&entry.path) {
                    assert_own_figures(entry.path, &own, me, other, &what);
                } else {
                    assert_own_only(&own, me, other, &what);
                }
                let (status, theirs) = w.send(me, "GET", &uri(&other.ws_id()), None).await?;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "GET {} theirs: {theirs}",
                    entry.path
                );
                let (status, none) = w.send(me, "GET", &uri(&absent), None).await?;
                assert_eq!(
                    status,
                    StatusCode::NOT_FOUND,
                    "GET {} absent: {none}",
                    entry.path
                );
                assert_eq!(
                    error_shape(&theirs),
                    error_shape(&none),
                    "GET {}",
                    entry.path
                );
                assert!(
                    leaks(&theirs, other).is_empty(),
                    "GET {} theirs: {theirs}",
                    entry.path
                );
            }
        }
    }
    assert_eq!(tested, 26, "the workspace GETs served");
    assert_eq!(figures, 5, "the workspace GETs of figures served");
    // The other side's workspace as the object of the caller's own workspace's grants is an absent object.
    let absent_object = format!("?object=workspace/{absent}");
    for (me, other) in w.pairs() {
        let base = format!("/api/v1/w/{}/grants", me.ws_id());
        let theirs = format!("{base}?object=workspace/{}", other.ws_id());
        let (status, answer) = w.send(me, "GET", &theirs, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "GET {theirs}: {answer}");
        let (status, none) = w
            .send(me, "GET", &format!("{base}{absent_object}"), None)
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "absent object: {none}");
        assert_eq!(error_shape(&answer), error_shape(&none), "GET {theirs}");
        assert!(leaks(&answer, other).is_empty(), "GET {theirs}: {answer}");
        // So are its catalog, schema and table; the caller's own are found.
        for (kind, mine, theirs) in [
            ("catalog", me.catalog, other.catalog),
            ("schema", me.schema, other.schema),
            ("table", me.table, other.table),
        ] {
            let of = |id: Uuid| format!("{base}?object={kind}/{id}");
            let (status, own) = w.send(me, "GET", &of(mine), None).await?;
            assert_eq!(status, StatusCode::OK, "GET {}: {own}", of(mine));
            let (status, answer) = w.send(me, "GET", &of(theirs), None).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "GET {}: {answer}",
                of(theirs)
            );
            let (_, none) = w.send(me, "GET", &of(Uuid::new_v4()), None).await?;
            assert_eq!(error_shape(&answer), error_shape(&none), "{kind}");
            assert!(leaks(&answer, other).is_empty(), "{kind}: {answer}");
        }
    }
    Ok(())
}

/// The one agent of the side that [`world`] made.
async fn agent(w: &World, side: &Side) -> Result<Uuid, Box<dyn Error>> {
    let mut tx = w.db.store.organization(side.org).await?;
    let id = sqlx::query_scalar("SELECT id FROM principals WHERE kind = 'agent'")
        .fetch_one(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(id)
}

/// The writes of a workspace with the other organization's workspace or objects: `404` as an absent one, and the
/// other side's rows stay as they were.
#[tokio::test]
async fn the_other_organizations_workspace_takes_no_write() -> TestResult {
    let w = world().await?;
    for (me, other) in w.pairs() {
        let theirs = other.ws_id();
        let sp = ServicePrincipalId::from_uuid(other.sp).to_string();
        let object = format!("workspace/{theirs}");
        let calls = [
            (
                "POST",
                format!("/api/v1/w/{theirs}/grants"),
                Some(json!({"object": object, "grantee": sp, "verbs": ["USE", "MANAGE"]})),
            ),
            (
                "DELETE",
                format!("/api/v1/w/{theirs}/grants"),
                Some(json!({"object": object, "grantee": sp, "verbs": ["USE"]})),
            ),
            (
                "POST",
                format!("/api/v1/w/{theirs}/access:explain"),
                Some(json!({"verb": "USE", "object": object})),
            ),
            (
                "PUT",
                format!(
                    "/api/v1/w/{theirs}/role-bindings/{}",
                    PersonId::from_uuid(me.admin)
                ),
                Some(json!({"roles": ["admin"]})),
            ),
            (
                "POST",
                format!("/api/v1/w/{theirs}/members"),
                Some(json!({"principal": PersonId::from_uuid(me.admin).to_string()})),
            ),
            ("DELETE", format!("/api/v1/w/{theirs}/members/{sp}"), None),
        ];
        for (method, uri, body) in calls {
            let (status, answer) = w.send(me, method, &uri, body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
            assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
        }
        // The other side's own view is unchanged: one grant row, its own.
        let mut tx = w.db.store.workspace(other.org, other.ws).await?;
        let rows: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT grantee_id, verb FROM grants WHERE workspace_id = $1 ORDER BY grantee_id, verb",
        )
        .bind(other.ws)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut want = vec![(other.sp, "USE".to_owned()), (other.team, "USE".to_owned())];
        want.sort();
        assert_eq!(rows, want);
        let bindings: Vec<(Uuid,)> = {
            let mut tx = w.db.store.workspace(other.org, other.ws).await?;
            let rows = sqlx::query_as(
                "SELECT principal_id FROM role_bindings WHERE workspace_id = $1 ORDER BY principal_id",
            )
            .bind(other.ws)
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            rows
        };
        // The admin's, the team's and the admitted agent's.
        let mut want = vec![(other.admin,), (other.team,), (agent(&w, other).await?,)];
        want.sort();
        assert_eq!(bindings, want);
        let mut tx = w.db.store.workspace(other.org, other.ws).await?;
        let members: Vec<(Uuid,)> = sqlx::query_as(
            "SELECT principal_id FROM workspace_members WHERE workspace_id = $1 ORDER BY principal_id",
        )
        .bind(other.ws)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut want = vec![(other.admin,), (other.sp,)];
        want.sort();
        assert_eq!(members, want);
    }
    Ok(())
}

/// The organization's lists and the caller's own show nothing of the other organization; the other side's team
/// and token by id are absent.
#[tokio::test]
async fn org_and_own_lists_show_nothing_of_the_other_organization() -> TestResult {
    let w = world().await?;
    let absent_team = format!("team/{}", TeamId::from_uuid(Uuid::new_v4()));
    let absent_token = TokenId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        let class = classes().find(|(p, _)| *p == entry.path).map(|(_, c)| *c);
        if !matches!(class, Some(Class::Org | Class::Me)) {
            continue;
        }
        tested += 1;
        for (me, other) in w.pairs() {
            let uri = match entry.path {
                "/api/v1/org/grants" => {
                    format!("{}?object=team/{}", entry.path, TeamId::from_uuid(me.team))
                }
                path => path.to_owned(),
            };
            let (status, answer) = w.send(me, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri}: {answer}");
            if entry.path == "/api/v1/limits" {
                // It names nobody: figures only.
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            } else {
                assert_own_only(&answer, me, other, &format!("GET {uri}"));
            }
        }
    }
    assert_eq!(tested, 15, "the organization and own GETs served");
    for (me, other) in w.pairs() {
        // The other side's team, by id, in the organization's grants.
        let theirs = format!(
            "/api/v1/org/grants?object=team/{}",
            TeamId::from_uuid(other.team)
        );
        let (status, answer) = w.send(me, "GET", &theirs, None).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
        let (status, none) = w
            .send(
                me,
                "GET",
                &format!("/api/v1/org/grants?object={absent_team}"),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
        assert_eq!(error_shape(&answer), error_shape(&none));
        // The other side's admin, by id, in the organization's role bindings.
        let uri = format!(
            "/api/v1/org/role-bindings/{}",
            PersonId::from_uuid(other.admin)
        );
        let (status, answer) = w
            .send(me, "PUT", &uri, Some(json!({"roles": ["org_admin"]})))
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "PUT {uri}: {answer}");
        // The other side's token, by id.
        let (status, answer) = w
            .send(
                me,
                "DELETE",
                &format!("/api/v1/me/tokens/{}", other.token_id),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
        let (status, none) = w
            .send(
                me,
                "DELETE",
                &format!("/api/v1/me/tokens/{absent_token}"),
                None,
            )
            .await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
        assert_eq!(error_shape(&answer), error_shape(&none));
        let (status, still) = w.send(other, "GET", "/api/v1/me/tokens", None).await?;
        assert_eq!(
            status,
            StatusCode::OK,
            "the other side's token still signs in: {still}"
        );
    }
    Ok(())
}
