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
//! [`served`] lists the module that mounts it. A module with a mount list of its own (people and teams, ID1-5) is
//! seen only when [`served`] and [`app`] add it: the suite moves to `platformd`'s own router when it has one. The
//! pre-sign-in routes name no organization, so they are classified and not tested by side, except
//! `GET /api/v1/auth/methods`, called once with both organizations in the database.

use std::error::Error;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use krishiv_platform_access::cache::Cache;
use krishiv_platform_access::capabilities::{Capabilities, mount_capabilities};
use krishiv_platform_access::check::DecisionCheck;
use krishiv_platform_access::decide::RoleCheck;
use krishiv_platform_access::explain::mount_explain;
use krishiv_platform_access::grant_routes::{GrantRoutes, mount_grants};
use krishiv_platform_access::org_grant_routes::{OrgGrantRoutes, mount_org_grants};
use krishiv_platform_access::role_routes::{RoleRoutes, mount_roles};
use krishiv_platform_access::shared::mount_shared;
use krishiv_platform_access::tag_assignment_routes::{TagAssignmentRoutes, mount_tag_assignments};
use krishiv_platform_access::tag_routes::{TagRoutes, mount_tags};
use krishiv_platform_api::health::{Health, mount_health};
use krishiv_platform_api::home::{Home, mount_home};
use krishiv_platform_api::idempotency::Idempotency;
use krishiv_platform_api::operation::{self, ResourceRef, Scope};
use krishiv_platform_api::operation_routes::{Operations, mount_operations};
use krishiv_platform_api::usage::{Usage, mount_usage};
use krishiv_platform_api::{
    ApiRouter, FrameConfig, Listener, Method, RouteEntry, RouteTable, frame_entries,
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
use krishiv_platform_catalog::volumes::route::{self as volume_routes, Files, mount_files};
use krishiv_platform_cost::budgets::Budgets;
use krishiv_platform_cost::watch::Sizes;
use krishiv_platform_ext::storage::checksum;
use krishiv_platform_ext::storage::folder::FolderBackend;
use krishiv_platform_identity::agent_routes;
use krishiv_platform_identity::authn::authenticate;
use krishiv_platform_identity::device;
use krishiv_platform_identity::routes::{self, AuthApi};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope, mcp_sign_in, oidc_provider_routes, own};
use krishiv_platform_jobs::jobs::Jobs;
use krishiv_platform_projects::room::Limits;
use krishiv_platform_projects::routes::{Projects, mount_projects, project_entries};
use krishiv_platform_records::hours::{Due, Outcome, UsageSplit};
use krishiv_platform_store::TenantTx;
use krishiv_platform_store::install::init_identity;
use krishiv_platform_telemetry::metrics::Metrics;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::clock::SystemClock;
use krishiv_platform_types::{
    BranchId, BudgetId, ComputeId, ConnectionId, FileWriteHandleId, JobId, McpClientId,
    OidcProviderId, OperationId, OrgId, PersonId, PlatformId, ProjectDeploymentId, RunId,
    ServicePrincipalId, TagId, TeamId, TokenId, VolumeId, WorkspaceId,
};
use platformd::catalog_objects::with_catalog_objects;
use platformd::connection_access::{ConnectionGrants, ConnectionResolver, with_connections};
use platformd::volume_access::PublicCheck;
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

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
    /// `/api/v1/me` and under it: the caller's own; the answer holds nothing of the other organization.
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
    /// own workspace ([`the_other_organizations_securables_are_absent`]).
    Securable,
    /// An OIDC provider by id: the other organization's is absent, to a read and to a change
    /// ([`the_other_organizations_oidc_providers_are_absent`]).
    Provider,
    /// An agent by id, and under it: the other organization's is absent, to a read and to a change
    /// ([`the_other_organizations_agents_are_absent`]).
    Agent,
    /// A pending device sign-in request by its user code: the other organization's is absent
    /// ([`the_other_organizations_device_request_is_absent`]).
    Device,
    /// Files of a volume by its id: the other organization's volume is absent, in either workspace
    /// ([`the_other_organizations_volume_files_are_absent`], over `serve`'s own access check).
    VolumeFiles,
    /// What an MCP client asks for: the other organization's client or workspace is absent
    /// ([`the_other_organizations_client_and_workspace_are_absent_to_a_consent`]).
    Consent,
    /// A governed tag by id: the other organization's is absent, to a read, a change and a delete
    /// ([`the_other_organizations_tags_are_absent`]).
    Tag,
    /// A job or run read: the other organization's workspace, job and run are absent
    /// ([`the_other_organizations_jobs_and_runs_are_absent`]).
    Jobs,
    /// A project read: the other organization's workspace, project and deployment are absent
    /// ([`the_other_organizations_projects_are_absent`]).
    Projects,
    /// In the table, served by no module yet (its handler is another row's); the reason names the row.
    NotServed(&'static str),
    /// Served by `platformd`'s own router, but not mounted by this suite, so its tenant isolation is not tested
    /// here; the reason says what is missing.
    NotInSuite(&'static str),
}

/// Every public `GET` of [`platformd::entries`], classified. Adding a `GET` to the table means adding it here.
const CLASSES: &[(&str, Class)] = &[
    ("/api/v1/version", Class::PreAuth),
    // The install's registry of audit actions: one fixed list, the same for every organization.
    ("/api/v1/audit/actions", Class::PreAuth),
    (
        "/api/v1/w/{ws}/statements/{statement}",
        Class::NotInSuite(
            "statements, computes' statement API: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/statements/{statement}/result",
        Class::NotInSuite(
            "statements, computes' statement API: this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies/compliance",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-policies/{policy}",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/computes/{compute}/decisions",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/compute-sizes",
        Class::NotServed(
            "computes, CM-T11 compute REST routes (platformd's `computes_mount`): this suite does not mount computes yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/queries",
        Class::NotServed(
            "queries, the query history (platformd's `mount_queries`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/queries/{query_id}",
        Class::NotServed(
            "queries, the query history (platformd's `mount_queries`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/versions",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/versions/{number}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/saved-queries/{saved_query}/diff",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/versions",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/versions/{number}",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/dashboards/{dashboard}/diff",
        Class::NotInSuite(
            "dashboards, saved queries and dashboards: the module's `tests/routes.rs` has the two workspaces",
        ),
    ),
    (
        "/api/v1/w/{ws}/alerts",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
    (
        "/api/v1/w/{ws}/alerts/{alert}",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
    (
        "/api/v1/w/{ws}/alerts/{alert}/evaluations",
        Class::NotServed("dashboards, alerts: a shape only, until the evaluator is there"),
    ),
    (
        "/api/v1/w/{ws}/objects/{object}/history",
        Class::NotServed(
            "records, an object's history: a shape only, until every change leaves its record",
        ),
    ),
    (
        "/api/v1/w/{ws}/alert-rules",
        Class::NotServed(
            "alert rules (platformd's `mount_alert_rules`): this suite does not mount them yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/alert-rules/{rule}",
        Class::NotServed(
            "alert rules (platformd's `mount_alert_rules`): this suite does not mount them yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/audit",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/audit/{record}",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/org/audit",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/org/audit/{record}",
        Class::NotServed(
            "records, the audit search (platformd's `mount_audit`): this suite does not mount it yet",
        ),
    ),
    (
        "/api/v1/w/{ws}/notebook-sessions/{session}",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/notebook-presence/{file}",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/kernels",
        Class::NotInSuite("notebooks: this suite does not mount them yet"),
    ),
    ("/api/v1/w/{ws}/operations/{op}", Class::ById),
    ("/api/v1/org/operations/{op}", Class::ById),
    ("/api/v1/w/{ws}/home", Class::Workspace),
    ("/api/v1/w/{ws}/health", Class::WorkspaceFigures),
    ("/api/v1/w/{ws}/me/capabilities", Class::Workspace),
    (
        "/api/v1/org/flags",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/org/flags/{flag}",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    (
        "/api/v1/w/{ws}/webhooks",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/webhooks/{webhook}",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/webhooks/{webhook}/deliveries",
        Class::NotInSuite("webhooks, `api.md` 8a: this suite does not mount them yet"),
    ),
    (
        "/api/v1/w/{ws}/flags",
        Class::NotInSuite("feature flags: `flag_routes.rs` has its own two-organization test"),
    ),
    ("/api/v1/auth/setup/{code}", Class::PreAuth),
    ("/api/v1/auth/oidc/{provider}/callback", Class::PreAuth),
    ("/api/v1/auth/methods", Class::PreAuth),
    ("/api/v1/auth/authorize", Class::PreAuth),
    (
        "/api/v1/auth/invitations/{code}",
        // The code's text names its organization and only that organization's rows are read, as the setup
        // code's; a code with another organization's id is `404` (identity `tests/people_routes.rs`).
        Class::PreAuth,
    ),
    // The install's verification keys: the same public set for every organization.
    ("/api/v1/auth/keys", Class::PreAuth),
    ("/api/v1/me", Class::Me),
    ("/api/v1/me/tokens", Class::Me),
    ("/api/v1/me/sessions", Class::Me),
    ("/api/v1/me/credentials", Class::Me),
    ("/api/v1/me/device-requests/{user_code}", Class::Device),
    ("/api/v1/me/client-consent", Class::Consent),
    (
        "/api/v1/org",
        Class::NotServed("organization read, TN1-1 part c"),
    ),
    (
        "/api/v1/org/quotas",
        Class::NotServed("organization quotas, the tenancy module"),
    ),
    (
        "/api/v1/org/workspaces",
        Class::NotServed("workspace list, TN1-1 part a"),
    ),
    (
        "/api/v1/org/workspaces/{ws}",
        Class::NotServed("workspace read, TN1-1 part a"),
    ),
    ("/api/v1/org/people", Class::NotServed("people, ID1-5")),
    (
        "/api/v1/org/people/{person}",
        Class::NotServed("people, ID1-5"),
    ),
    (
        "/api/v1/org/people/{person}/owned",
        Class::NotServed("people, ID1-5"),
    ),
    ("/api/v1/org/teams", Class::NotServed("teams, ID1-5")),
    ("/api/v1/org/teams/{team}", Class::NotServed("teams, ID1-5")),
    (
        "/api/v1/org/teams/{team}/members",
        Class::NotServed("teams, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/tokens",
        Class::NotServed("service principals, ID1-5"),
    ),
    (
        "/api/v1/org/service-principals/{service_principal}/trust-rules",
        Class::NotServed("service principals, ID1-5"),
    ),
    ("/api/v1/org/agents", Class::Org),
    ("/api/v1/org/agents/{agent}", Class::Agent),
    ("/api/v1/org/agents/{agent}/credentials", Class::Agent),
    ("/api/v1/w/{ws}/agents", Class::Workspace),
    ("/api/v1/org/oidc-providers", Class::Org),
    ("/api/v1/org/oidc-providers/{provider}", Class::Provider),
    (
        "/api/v1/org/settings/{key}",
        // A key of a closed list, no object id: the path cannot name the other organization. Identity
        // `tests/org_settings.rs` checks that one organization's write leaves the other's value at its default.
        Class::NotInSuite("organization settings: a closed list of keys, no organization's object"),
    ),
    (
        "/api/v1/org/system/health",
        // An organization admin's page of the install's own state (no object of any organization), mounted by
        // `serve` only; its refusals are in `tests/system_health.rs`.
        Class::NotInSuite("system health, OP1-c2: the install's state, no organization's object"),
    ),
    ("/api/v1/org/role-bindings", Class::Org),
    ("/api/v1/org/grants", Class::Org),
    ("/api/v1/org/cost-tags", Class::Org),
    (
        "/api/v1/w/{ws}/settings/{key}",
        Class::NotServed("workspace settings, TN1-1 part c"),
    ),
    (
        "/api/v1/w/{ws}/members",
        Class::NotServed("workspace members, ID1-5"),
    ),
    (
        "/api/v1/w/{ws}/principals",
        Class::NotServed("workspace principals, ID1-5"),
    ),
    ("/api/v1/w/{ws}/volumes/{vol}/files", Class::VolumeFiles),
    (
        "/api/v1/w/{ws}/volumes/{vol}/files/{path}",
        Class::VolumeFiles,
    ),
    (
        "/api/v1/w/{ws}/volumes/{vol}/files/{path}/versions",
        Class::VolumeFiles,
    ),
    (
        "/api/v1/w/{ws}/volumes/{vol}/uploads/{handle}",
        Class::VolumeFiles,
    ),
    ("/api/v1/w/{ws}/role-bindings", Class::Workspace),
    ("/api/v1/w/{ws}/grants", Class::Workspace),
    ("/api/v1/w/{ws}/shared", Class::Workspace),
    ("/api/v1/w/{ws}/tags", Class::Workspace),
    ("/api/v1/w/{ws}/tags/{tag}", Class::Tag),
    ("/api/v1/w/{ws}/tags/{tag}/assignments", Class::Tag),
    ("/api/v1/w/{ws}/dropped", Class::Workspace),
    (
        "/api/v1/w/{ws}/secrets",
        Class::NotServed("secrets, CR1-T: the store and the handlers of the secrets' routes"),
    ),
    ("/api/v1/w/{ws}/usage", Class::Workspace),
    ("/api/v1/w/{ws}/budgets", Class::Workspace),
    ("/api/v1/w/{ws}/budgets/{budget}", Class::Budget),
    ("/api/v1/w/{ws}/budgets/{budget}/status", Class::Budget),
    ("/api/v1/w/{ws}/catalogs", Class::Workspace),
    ("/api/v1/w/{ws}/catalogs/{cat}", Class::Securable),
    ("/api/v1/w/{ws}/catalogs/{cat}/schemas", Class::Securable),
    ("/api/v1/w/{ws}/schemas/{sch}", Class::Securable),
    ("/api/v1/w/{ws}/schemas/{sch}/objects", Class::Securable),
    ("/api/v1/w/{ws}/objects/{id}", Class::Securable),
    ("/api/v1/w/{ws}/lookup", Class::Securable),
    ("/api/v1/w/{ws}/tables/{id}/commits", Class::Securable),
    ("/api/v1/w/{ws}/context", Class::Workspace),
    ("/api/v1/w/{ws}/tables/{id}/stats", Class::Securable),
    ("/api/v1/w/{ws}/branches", Class::Workspace),
    ("/api/v1/w/{ws}/branches/{branch}", Class::Securable),
    ("/api/v1/w/{ws}/connections", Class::Workspace),
    ("/api/v1/w/{ws}/connections/{con}", Class::Securable),
    ("/api/v1/w/{ws}/jobs", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/{job}", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/{job}/versions", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/fires", Class::Jobs),
    ("/api/v1/w/{ws}/jobs/fires/preview", Class::Jobs),
    ("/api/v1/w/{ws}/runs", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}/tasks", Class::Jobs),
    ("/api/v1/w/{ws}/runs/{run}/events", Class::Jobs),
    ("/api/v1/w/{ws}/projects", Class::Projects),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}",
        Class::Projects,
    ),
    (
        "/api/v1/w/{ws}/projects/{project}/targets/{target}/deployments/{deployment}/bundle",
        Class::Projects,
    ),
];

/// The entries this suite's router serves: the modules' own mount lists, kept in step with [`app`] by hand. A
/// module that mounts through a new list of its own is not seen until it is added here and there.
fn served() -> Vec<&'static RouteEntry> {
    let mut entries = frame_entries();
    entries.extend(routes::entries());
    entries.extend(own::entries());
    entries.extend(oidc_provider_routes::entries());
    entries.extend(agent_routes::entries());
    entries.extend(krishiv_platform_access::entries());
    entries.extend(krishiv_platform_cost::entries());
    entries.extend(krishiv_platform_catalog::api::entries());
    entries.extend(krishiv_platform_catalog::context::routes::entries());
    entries.extend(krishiv_platform_catalog::connections::routes::entries());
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
    /// A connection of the workspace.
    connection: Uuid,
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
    let [catalog, schema, table, branch, connection] = std::array::from_fn(|_| Uuid::new_v4());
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
            "INSERT INTO table_commit_stats (org_id, workspace_id, table_id, seq, snapshot_id, format_version, \
                                             operation) \
             VALUES ($1, $2, $4, 1, 1, 2, $4::text)",
            vec![table],
        ),
        (
            "INSERT INTO branches (org_id, workspace_id, id, name, name_key, scope, table_id, created_by, expires_at) \
             VALUES ($1, $2, $4, 'dev', 'dev', 'table', $5, $3, now() + interval '1 day')",
            vec![branch, table],
        ),
        (
            "INSERT INTO connections (org_id, workspace_id, id, name, name_key, kind, options, owner_id, \
                                      database_identity, created_by) \
             VALUES ($1, $2, $4, 'shop', 'shop', 'postgres', \
                     jsonb_build_object('host', $4::text, 'database', 'shop', 'user', 'reader'), $3, \
                     'address:' || $4::text, $3)",
            vec![connection],
        ),
    ] {
        let mut binds = vec![org, ws, admin];
        binds.extend(ids);
        exec(db, org, Some(ws), sql, &binds).await?;
    }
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
        connection,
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
    let api = AuthApi::new(db.store.clone(), "krishiv.example.com", "0.1.0");
    let table = RouteTable::new(served()).map_err(|p| format!("the table is valid: {p:?}"))?;
    let check = DecisionCheck::new(db.store.clone(), Arc::new(Cache::default()))
        .with("connection", Arc::new(ConnectionResolver));
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(check))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    let router = mount_operations(router, &Operations::new(db.store.clone()))?;
    // The health page with no part: `unavailable`, `200` for the caller's own workspace.
    let router = mount_health(router, &Health::new(db.store.clone()))?;
    let router = mount_home(router, &Home::new(db.store.clone()))?
        .mount_version()?
        .mount_audit_actions()?;
    let router = oidc_provider_routes::mount(own::mount(routes::mount(router)?)?)?;
    let router = agent_routes::mount(router)?;
    let grants = with_connections(with_catalog_objects(GrantRoutes::new(db.store.clone())));
    let router = mount_shared(
        mount_explain(mount_grants(router, &grants)?, &grants)?,
        &grants,
    )?;
    let router = mount_roles(router, &RoleRoutes::new(db.store.clone()))?;
    let router = mount_tags(router, &TagRoutes::new(db.store.clone()))?;
    let router = mount_tag_assignments(
        router,
        &TagAssignmentRoutes::new(TagRoutes::new(db.store.clone()), grants.clone()),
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
        Arc::new(SystemClock),
        Arc::new(RoleCheck::new(db.store.clone())),
        Sizes {
            cores: [("small".to_owned(), 4)].into(),
            rates: [].into(),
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
    let jobs = Jobs::new(
        db.store.clone(),
        Arc::new(RoleCheck::new(db.store.clone())),
        Arc::new(Metrics::new()),
    );
    let router = krishiv_platform_jobs::mount(router, &jobs)?;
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
        if uri.contains("/connections/") && method != "GET" {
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
        _ => vec![String::new()],
    }
}

/// A project `name` of `s` with the shared target `prod` of the admin and one deployment of it that holds its files:
/// the deployment's id.
async fn a_deployed_project(
    db: &TestDb,
    s: &Side,
    name: &'static str,
) -> Result<String, Box<dyn Error>> {
    let [project, target_name, target, deployment] = [(); 4].map(|()| Uuid::new_v4());
    let mut tx = db.store.workspace(s.org, s.ws).await?;
    let rows: [(&str, &[Uuid]); 5] = [
        (
            "INSERT INTO projects (org_id, workspace_id, id, name, created_by) VALUES ($1, $2, $3, $5, $4)",
            &[project, s.admin],
        ),
        (
            "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, created_by) \
             VALUES ($1, $2, $3, $4, 'prod', false, $5)",
            &[target_name, project, s.admin],
        ),
        (
            "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
             VALUES ($1, $2, $3, $4, false, $5)",
            &[target, target_name, s.admin],
        ),
        (
            "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) \
             VALUES ($1, $2, decode(repeat('11', 32), 'hex'), 'tar'::bytea, 3)",
            &[],
        ),
        (
            "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                              resolved_hash, outcome, ended_at) \
             VALUES ($1, $2, $3, $4, $5, decode(repeat('11', 32), 'hex'), decode(repeat('11', 32), 'hex'), \
                     'done', now())",
            &[deployment, target, s.admin],
        ),
    ];
    for (at, (sql, binds)) in rows.into_iter().enumerate() {
        let mut query = sqlx::query(sql).bind(s.org).bind(s.ws);
        for bind in binds {
            query = query.bind(*bind);
        }
        if at == 0 {
            query = query.bind(name);
        }
        query.execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(ProjectDeploymentId::from_uuid(deployment).to_string())
}

/// Every project `GET`: with the caller's own workspace, project and deployment it answers `200` and shows nothing of
/// the other side; with the other organization's workspace, or its project or deployment in the caller's own
/// workspace, it answers as an absent one does.
#[tokio::test]
async fn the_other_organizations_projects_are_absent() -> TestResult {
    let w = world().await?;
    let a = (
        "alpha-sales",
        a_deployed_project(&w.db, &w.a, "alpha-sales").await?,
    );
    let b = (
        "beta-sales",
        a_deployed_project(&w.db, &w.b, "beta-sales").await?,
    );
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let absent_deployment = ProjectDeploymentId::from_uuid(Uuid::now_v7()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c)
            != Some(Class::Projects)
        {
            continue;
        }
        tested += 1;
        for ((me, other), (mine, theirs)) in w.pairs().into_iter().zip([(&a, &b), (&b, &a)]) {
            let at = |ws: &str, project: &str, deployment: &str| {
                entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{project}", project)
                    .replace("{target}", "prod")
                    .replace("{deployment}", deployment)
            };
            let uri = at(&me.ws_id(), mine.0, &mine.1);
            // The bundle is a tar, so the body is read as text.
            let request = Request::get(uri.as_str())
                .header(header::AUTHORIZATION, format!("Bearer {}", me.token))
                .body(Body::empty())?;
            let response = w.app.clone().oneshot(request).await?;
            let status = response.status();
            let own = to_bytes(response.into_body(), 1 << 20).await?;
            let own = Value::String(String::from_utf8_lossy(&own).into_owned());
            assert_eq!(status, StatusCode::OK, "GET {uri}: {own}");
            assert!(leaks(&own, other).is_empty(), "GET {uri}: {own}");
            assert!(!own.to_string().contains(theirs.0), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.1), "GET {uri}: {own}");
            let mut absent = vec![(
                at(&other.ws_id(), theirs.0, &theirs.1),
                at(&absent_ws, "nothing", &absent_deployment),
            )];
            if entry.path.contains("{project}") {
                absent.push((
                    at(&me.ws_id(), theirs.0, &theirs.1),
                    at(&me.ws_id(), "nothing", &absent_deployment),
                ));
            }
            if entry.path.contains("{deployment}") {
                absent.push((
                    at(&me.ws_id(), mine.0, &theirs.1),
                    at(&me.ws_id(), mine.0, &absent_deployment),
                ));
            }
            for (their_uri, none_uri) in absent {
                let (status, answer) = w.send(me, "GET", &their_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {their_uri}: {answer}");
                assert!(
                    leaks(&answer, other).is_empty(),
                    "GET {their_uri}: {answer}"
                );
                let (status, none) = w.send(me, "GET", &none_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {none_uri}: {none}");
            }
        }
    }
    assert_eq!(tested, 5, "the project GETs served");
    Ok(())
}

/// The [`Class::Workspace`] routes whose answer names no object at all, so it cannot show one of the caller's own: the
/// capabilities are kinds, pages and verbs.
const NAMES_NO_OBJECT: &[&str] = &[
    "/api/v1/w/{ws}/me/capabilities",
    // The world makes no tag: the list is empty.
    "/api/v1/w/{ws}/tags",
];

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
        match CLASSES.iter().find(|(path, _)| *path == entry.path) {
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
    for (path, _) in CLASSES {
        if !public_gets().iter().any(|e| e.path == *path) {
            problems.push(format!(
                "CLASSES lists {path}, which the table has no GET of"
            ));
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
}

/// A device request's page lookup finds the caller's organization's request by its user code; the other
/// organization's user code answers as a code that names no request does.
#[tokio::test]
async fn the_other_organizations_device_request_is_absent() -> TestResult {
    let w = world().await?;
    let tested = public_gets()
        .iter()
        .filter(|e| {
            CLASSES
                .iter()
                .any(|(p, c)| *p == e.path && *c == Class::Device)
        })
        .count();
    assert_eq!(tested, 1, "the device request GETs served");
    let path = |code: &str| format!("/api/v1/me/device-requests/{code}");
    for (me, other) in w.pairs() {
        let (status, answer) = w.send(me, "GET", &path(&me.user_code), None).await?;
        assert_eq!(status, StatusCode::OK, "own request: {answer}");
        assert!(leaks(&answer, other).is_empty(), "own request: {answer}");
        let (status, theirs) = w.send(me, "GET", &path(&other.user_code), None).await?;
        let (absent_status, absent) = w.send(me, "GET", &path("BCDF-GHJK"), None).await?;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "the other's request: {theirs}"
        );
        assert_eq!(
            (status, error_shape(&theirs)),
            (absent_status, error_shape(&absent))
        );
    }
    Ok(())
}

/// A volume of `side` that its admin owns, holding one file `<org>.csv`; the volume's id.
async fn volume_with_a_file(db: &TestDb, side: &Side) -> Result<Uuid, Box<dyn Error>> {
    let (catalog, schema, volume) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for (sql, binds) in [
        (
            "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by) \
             VALUES ($1, $2, $3, 'c', 'c', 'managed', $4, $4)",
            vec![side.org, side.ws, catalog, side.admin],
        ),
        (
            "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 's', 's', $5, $5)",
            vec![side.org, side.ws, schema, catalog, side.admin],
        ),
        (
            "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, created_by) \
             VALUES ($1, $2, $3, $4, 'volume', 'volume', 'v', 'v', $5, $5)",
            vec![side.org, side.ws, volume, schema, side.admin],
        ),
        (
            "INSERT INTO volumes (org_id, workspace_id, object_id, kind, location, versions, created_by) \
             VALUES ($1, $2, $3, 'managed', 'w/v/1/', true, $4)",
            vec![side.org, side.ws, volume, side.admin],
        ),
        (
            "INSERT INTO volume_files (org_id, workspace_id, id, volume_id, path, version_token, version_seq, \
             head_object, head_written_by, size) \
             VALUES ($1, $2, gen_random_uuid(), $3, $1::text || '.csv', $1, 1, 'w/v/1/f', $4, 1)",
            vec![side.org, side.ws, volume, side.admin],
        ),
        // An open upload of that file by the side's admin; its handle has the volume's id.
        (
            "INSERT INTO file_write_handles (org_id, workspace_id, id, file_id, principal_id, created_by, \
             if_version, principal_kind, staging_key, expires_at, upload_id, upload_size, upload_part_sizes, upload_part_sha256) \
             SELECT $1, $2, $3, id, $4, $4, version_token, 'person', \
             concat('o/', $1::text, '/w/', $2::text, '/v/', $3::text, '/.staging/', $3::text), \
             clock_timestamp() + interval '1 hour', '1-1', 1, ARRAY[1::bigint], ARRAY['x'] \
             FROM volume_files WHERE volume_id = $3",
            vec![side.org, side.ws, volume, side.admin],
        ),
    ] {
        exec(db, side.org, Some(side.ws), sql, &binds).await?;
    }
    Ok(volume)
}

/// The files of a volume, over the access check `serve` uses: the other organization's volume answers as an absent
/// one does, under its own workspace and under the caller's, to a list, a read, a delete, an upload's start, the read
/// of an open upload and a restore.
#[tokio::test]
async fn the_other_organizations_volume_files_are_absent() -> TestResult {
    let mut w = world().await?;
    let tested = CLASSES
        .iter()
        .filter(|(_, c)| *c == Class::VolumeFiles)
        .count();
    assert_eq!(tested, 4, "the volume file GETs served");
    let api = AuthApi::new(w.db.store.clone(), "krishiv.example.com", "0.1.0");
    let table = RouteTable::new(volume_routes::entries()).map_err(|p| format!("{p:?}"))?;
    let router = ApiRouter::<AuthApi>::new(table, Listener::Public)
        .access(Arc::new(PublicCheck::new(&w.db.store)))
        .idempotency(Idempotency::new(w.db.store.clone(), Arc::new(SystemClock)))
        .authenticate(axum::middleware::from_fn_with_state(
            api.clone(),
            authenticate,
        ));
    // Nothing here reaches the store: a folder gives no URL of a file that is there (`409`).
    let backend = Arc::new(FolderBackend::new("/nonexistent/krishiv-isolation"));
    let files = Files::new(w.db.store.clone(), backend);
    w.app = mount_files(router, &files)?.finish(api, FrameConfig::default())?;

    let volumes = [
        volume_with_a_file(&w.db, &w.a).await?,
        volume_with_a_file(&w.db, &w.b).await?,
    ];
    for ((me, other), (mine, theirs)) in w
        .pairs()
        .into_iter()
        .zip([(volumes[0], volumes[1]), (volumes[1], volumes[0])])
    {
        let files = |ws: &Side, volume: Uuid| {
            format!(
                "/api/v1/w/{}/volumes/{}/files",
                ws.ws_id(),
                VolumeId::from_uuid(volume)
            )
        };
        let (status, own) = w.send(me, "GET", &files(me, mine), None).await?;
        assert_eq!(status, StatusCode::OK, "{own}");
        assert_own_only(&own, me, other, "the caller's files");
        let name = format!("{}.csv", me.org);
        let (status, own) = w
            .send(me, "GET", &format!("{}/{name}", files(me, mine)), None)
            .await?;
        assert_eq!(status, StatusCode::CONFLICT, "the file is there: {own}");
        let upload_of = |volume: Uuid| format!("uploads/{}", FileWriteHandleId::from_uuid(volume));
        let uri = files(me, mine).replace("/files", &format!("/{}", upload_of(mine)));
        let (status, own) = w.send(me, "GET", &uri, None).await?;
        assert_eq!(
            status,
            StatusCode::CONFLICT,
            "the upload is there, its parts are not: {own}"
        );

        let name = format!("{}.csv", other.org);
        let upload = json!({"path": "a.csv", "size": 1,
            "parts": [{"number": 1, "size": 1, "sha256": checksum::full_sha256(b"1")}]});
        let restore = json!({"version": "s1", "if_version": other.org});
        for (method, rest, body) in [
            ("GET", String::new(), None),
            ("GET", format!("/{name}"), None),
            ("GET", format!("/{name}/versions"), None),
            ("GET", format!("/{name}/versions?deleted=true"), None),
            ("GET", format!("/../{}", upload_of(theirs)), None),
            ("DELETE", format!("/{name}?if_version={}", other.org), None),
            ("POST", ":upload".to_owned(), Some(upload)),
            ("POST", format!("/{name}:restore"), Some(restore)),
        ] {
            let mut shapes = Vec::new();
            for (ws, volume) in [(other, theirs), (me, theirs), (me, Uuid::new_v4())] {
                let uri = format!("{}{rest}", files(ws, volume)).replace("/files/../", "/");
                let (status, answer) = w.send(me, method, &uri, body.clone()).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
                shapes.push(error_shape(&answer));
            }
            assert!(
                shapes.iter().all(|s| *s == shapes[0]),
                "{method}: {shapes:?}"
            );
        }
        let mut tx = w.db.store.workspace(other.org, other.ws).await?;
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM volume_files WHERE volume_id = $1 AND deleted_at IS NULL",
        )
        .bind(theirs)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        assert_eq!(live, 1, "the other side's file is untouched");
    }
    Ok(())
}

/// The consent page's read shows the caller's own client and workspace; with the other organization's client it answers
/// as with a client that is not registered, and with the other's workspace as with one that does not exist.
#[tokio::test]
async fn the_other_organizations_client_and_workspace_are_absent_to_a_consent() -> TestResult {
    let w = world().await?;
    let tested = public_gets()
        .iter()
        .filter(|e| {
            CLASSES
                .iter()
                .any(|(p, c)| *p == e.path && *c == Class::Consent)
        })
        .count();
    assert_eq!(tested, 1, "the consent GETs served");
    let path = |client: Uuid, ws: Uuid| {
        format!(
            "/api/v1/me/client-consent?response_type=code&client_id={}&redirect_uri={CLIENT_REDIRECT}\
             &code_challenge=E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM&code_challenge_method=S256\
             &resource=https://krishiv.example.com/w/{}/mcp",
            McpClientId::from_uuid(client),
            WorkspaceId::from_uuid(ws),
        )
    };
    for (me, other) in w.pairs() {
        let (status, answer) = w.send(me, "GET", &path(me.client, me.ws), None).await?;
        assert_eq!(status, StatusCode::OK, "own request: {answer}");
        assert!(leaks(&answer, other).is_empty(), "own request: {answer}");
        for (theirs, none, refused) in [
            (
                path(other.client, me.ws),
                path(Uuid::new_v4(), me.ws),
                StatusCode::BAD_REQUEST,
            ),
            (
                path(me.client, other.ws),
                path(me.client, Uuid::new_v4()),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let (status, theirs) = w.send(me, "GET", &theirs, None).await?;
            let (absent_status, absent) = w.send(me, "GET", &none, None).await?;
            assert_eq!(status, refused, "the other's: {theirs}");
            assert_eq!(
                (status, error_shape(&theirs)),
                (absent_status, error_shape(&absent))
            );
        }
    }
    Ok(())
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
        let class = CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c);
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
                        entry.path.replace("{ws}", ws),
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
                    assert!(leaks(&own, other).is_empty(), "{what}: {own}");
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
    assert_eq!(tested, 13, "the workspace GETs served");
    assert_eq!(figures, 1, "the workspace GETs of figures served");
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

/// Each `GET` of a securable answers the caller's own in its own workspace. The other organization's is absent by its id
/// in the caller's workspace, and by id and name in its own, with the body an absent id gets; a `PATCH` too.
#[tokio::test]
async fn the_other_organizations_securables_are_absent() -> TestResult {
    let w = world().await?;
    let paths: Vec<&str> = public_gets()
        .iter()
        .map(|e| e.path)
        .filter(|p| {
            CLASSES
                .iter()
                .any(|(q, c)| p == q && *c == Class::Securable)
        })
        .collect();
    assert_eq!(paths.len(), 10, "the securables' GETs served");
    let uri = |path: &str, ws: &str, [catalog, schema, table, branch, connection]: [Uuid; 5]| {
        let uri = path
            .replace("{ws}", ws)
            .replace("{cat}", &catalog.to_string())
            .replace("{sch}", &schema.to_string())
            .replace("{id}", &table.to_string())
            .replace("{branch}", &BranchId::from_uuid(branch).to_string())
            .replace("{con}", &ConnectionId::from_uuid(connection).to_string());
        if path.ends_with("/lookup") {
            format!("{uri}?name=main.sales.orders")
        } else {
            uri
        }
    };
    let ids = |s: &Side| [s.catalog, s.schema, s.table, s.branch, s.connection];
    for (me, other) in w.pairs() {
        for path in &paths {
            let own = uri(path, &me.ws_id(), ids(me));
            let (status, answer) = w.send(me, "GET", &own, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {own}: {answer}");
            assert_own_only(&answer, me, other, &format!("GET {own}"));

            let none = [(); 5].map(|()| Uuid::new_v4());
            let absent = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
            let (status, gone) = w.send(me, "GET", &uri(path, &absent, none), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {path} absent: {gone}");
            let mut theirs = vec![uri(path, &other.ws_id(), ids(other))];
            // A lookup names no id: in the caller's workspace the name is the caller's own.
            if !path.ends_with("/lookup") {
                theirs.push(uri(path, &me.ws_id(), ids(other)));
                theirs.push(uri(path, &me.ws_id(), none));
            }
            for uri in theirs {
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}: {answer}");
                assert_eq!(error_shape(&answer), error_shape(&gone), "GET {uri}");
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            }
        }
        for ws in [me.ws_id(), other.ws_id()] {
            let uri = format!("/api/v1/w/{ws}/objects/{}", other.table);
            let body = json!({"comment": "not yours"});
            let (status, answer) = w.send(me, "PATCH", &uri, Some(body)).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "PATCH {uri}: {answer}");
            let branch = BranchId::from_uuid(other.branch);
            let uri = format!("/api/v1/w/{ws}/branches/{branch}");
            let (status, answer) = w.send(me, "DELETE", &uri, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "DELETE {uri}: {answer}");
            let connection = ConnectionId::from_uuid(other.connection);
            let uri = format!("/api/v1/w/{ws}/connections/{connection}");
            for (method, body) in [("PATCH", Some(json!({"name": "mine"}))), ("DELETE", None)] {
                let (status, answer) = w.send(me, method, &uri, body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
            }
        }
    }
    for s in [&w.a, &w.b] {
        let uri = format!("/api/v1/w/{}/objects/{}", s.ws_id(), s.table);
        let (_, answer) = w.send(s, "GET", &uri, None).await?;
        assert_eq!(
            (&answer["comment"], &answer["version"]),
            (&Value::Null, &json!(1))
        );
    }
    Ok(())
}

/// `GET /api/v1/auth/methods` shows the install's organization's providers only (`tenancy.md` section 4 rule 7):
/// with A the install's organization and an enabled provider on each side, the answer holds A's provider and not
/// B's id or name, and no other id of B (no organization was the install's, so the route answered its default set
/// and the test could not fail; A's own ids are not a leak in A's answer). A's list also holds the world's own
/// `Entra` provider (by name, so first).
#[tokio::test]
async fn the_sign_in_methods_show_the_install_organizations_providers_only() -> TestResult {
    let w = world().await?;
    let mut tx = w.db.store.cross_organization().await?;
    init_identity(&mut tx, w.a.org, Some("eu-1"), None).await?;
    tx.commit().await?;
    let (a_provider, b_provider) = (Uuid::new_v4(), Uuid::new_v4());
    for (side, provider, sql) in [
        (
            &w.a,
            a_provider,
            "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
             VALUES ($1, $2, 'Okta of A', 'https://a.example.com', 'krishiv', 'env:OIDC')",
        ),
        (
            &w.b,
            b_provider,
            "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
             VALUES ($1, $2, 'Okta of B', 'https://b.example.com', 'krishiv', 'env:OIDC')",
        ),
    ] {
        exec(&w.db, side.org, None, sql, &[side.org, provider]).await?;
    }
    let (status, answer) = w.send(&w.a, "GET", "/api/v1/auth/methods", None).await?;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["oidc"],
        json!([
            {"id": OidcProviderId::from_uuid(w.a.provider).to_string(), "name": "Entra"},
            {"id": OidcProviderId::from_uuid(a_provider).to_string(), "name": "Okta of A"},
        ]),
        "{answer}"
    );
    let text = answer.to_string();
    assert!(!text.contains("Okta of B"), "{answer}");
    assert!(
        !text.contains(&OidcProviderId::from_uuid(b_provider).to_string())
            && !text.contains(&b_provider.to_string()),
        "{answer}"
    );
    assert!(leaks(&answer, &w.b).is_empty(), "{answer}");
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
    }
    Ok(())
}

/// The other organization's budget is absent by its id, under either workspace, for every method; it stays as it was.
#[tokio::test]
async fn the_other_organizations_budget_is_absent() -> TestResult {
    let w = world().await?;
    let absent = BudgetId::from_uuid(Uuid::now_v7()).to_string();
    let at = |ws: &str, budget: &str| format!("/api/v1/w/{ws}/budgets/{budget}");
    let paths: Vec<_> = public_gets()
        .iter()
        .map(|e| e.path)
        .filter(|path| CLASSES.contains(&(*path, Class::Budget)))
        .collect();
    assert_eq!(paths.len(), 2, "the budget GETs served");
    for (me, other) in w.pairs() {
        for path in &paths {
            let uri = |ws: &str, budget: &str| path.replace("{ws}", ws).replace("{budget}", budget);
            let own = uri(&me.ws_id(), &me.budget);
            let (status, answer) = w.send(me, "GET", &own, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {own}: {answer}");
            assert_own_only(&answer, me, other, &own);
            let (status, none) = w.send(me, "GET", &uri(&me.ws_id(), &absent), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "absent: {none}");
            let theirs = uri(&me.ws_id(), &other.budget);
            let (status, answer) = w.send(me, "GET", &theirs, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "GET {theirs}: {answer}");
            assert_eq!(error_shape(&answer), error_shape(&none), "GET {theirs}");
            for budget in [&other.budget, &me.budget] {
                let uri = uri(&other.ws_id(), budget);
                let (status, answer) = w.send(me, "GET", &uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "GET {uri}: {answer}");
            }
        }
        for ws in [me.ws_id(), other.ws_id()] {
            let uri = at(&ws, &other.budget);
            for (method, body) in [("PATCH", Some(json!({ "amount": 1 }))), ("DELETE", None)] {
                let (status, answer) = w.send(me, method, &uri, body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
            }
        }
        let kept = at(&other.ws_id(), &other.budget);
        let (status, answer) = w.send(other, "GET", &kept, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {kept}: {answer}");
        assert_eq!(answer["amount"], 100, "{answer}");
    }
    Ok(())
}

/// A budget that a route makes names its scope as the split writes it into the day sums: otherwise it would count
/// nothing and look healthy. No route gives a compute a team yet, so the hour's team is set here.
#[tokio::test]
async fn a_budget_counts_what_the_split_writes_for_its_scope() -> TestResult {
    let w = world().await?;
    let (s, compute, member) = (&w.a, Uuid::new_v4(), Uuid::new_v4());
    let make = "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
                backend, spark_version, owner_principal, created_by) VALUES ($1, $2, $3, 'etl', 'etl', \
                'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', '4.1', $4, $4)";
    exec(
        &w.db,
        s.org,
        Some(s.ws),
        make,
        &[s.org, s.ws, compute, s.admin],
    )
    .await?;
    let uri = format!("/api/v1/w/{}/budgets", s.ws_id());
    let scope = json!({ "kind": "compute", "id": ComputeId::from_uuid(compute).to_string() });
    let body = json!({ "name": "etl", "scope": scope, "unit": "core_hours", "amount": 100 });
    let (status, answer) = w.send(s, "POST", &uri, Some(body)).await?;
    assert_eq!(status, StatusCode::CREATED, "{answer}");

    let hour = 3_600_000_000;
    let now = jiff::Timestamp::now().as_microsecond();
    let due = Due {
        org: s.org,
        workspace: s.ws,
        compute,
        member,
        hour: now - now.rem_euclid(hour) - 5 * hour,
    };
    let split = UsageSplit::new(w.db.store.clone(), [("small".to_owned(), 4)].into());
    // Two stretches of ten minutes; the hour has its team from the second split on. Their start comes from
    // `due.hour`, not from the database's clock, so the hour may turn while the test runs.
    let ran = "INSERT INTO compute_intervals (org_id, workspace_id, id, compute_id, compute_name, member_id, size, \
               started_at, stopped_at, billable, bill_reason) \
               SELECT $1, $2, gen_random_uuid(), $3, 'etl', $4, 'small', h, h + interval '10 minutes', true, 'normal' \
               FROM (SELECT timestamptz 'epoch' + $5 * interval '1 microsecond' AS h) AS at";
    for minute in [0, 20] {
        let mut tx = w.db.store.workspace(s.org, s.ws).await?;
        sqlx::query(ran)
            .bind(s.org)
            .bind(s.ws)
            .bind(compute)
            .bind(member)
            .bind(due.hour + minute * 60_000_000)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        assert_eq!(
            split.split_hour(&due).await?,
            Outcome::Written,
            "minute {minute}"
        );
        let owned = "UPDATE usage_hour_state SET owner_team_id = $2 WHERE compute_id = $1::text";
        exec(&w.db, s.org, Some(s.ws), owned, &[compute, s.team]).await?;
    }
    let mut tx = w.db.store.workspace(s.org, s.ws).await?;
    let counted: Vec<(String, i64)> = sqlx::query_as(
        "SELECT b.name, sum(d.quantity_us)::bigint FROM budgets b \
         JOIN usage_day_sums d USING (org_id, workspace_id, dimension, value) GROUP BY b.name ORDER BY b.name",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    let minutes = 1_200_000_000;
    assert_eq!(
        counted,
        [("etl".to_owned(), minutes), ("team".to_owned(), minutes)]
    );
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
        let class = CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c);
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
            assert_own_only(&answer, me, other, &format!("GET {uri}"));
        }
    }
    assert_eq!(tested, 9, "the organization and own GETs served");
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

/// An operation of the other organization, by id: `404` as an absent one, in the caller's own workspace and in its
/// organization's operations; the caller's own answers `200`.
#[tokio::test]
async fn the_other_organizations_operations_are_absent() -> TestResult {
    let w = world().await?;
    let absent = OperationId::from_uuid(Uuid::now_v7());
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c)
            != Some(Class::ById)
        {
            continue;
        }
        tested += 1;
        for (me, other) in w.pairs() {
            let (own, theirs) = if entry.path.starts_with("/api/v1/org/") {
                (me.org_op, other.org_op)
            } else {
                (me.ws_op, other.ws_op)
            };
            let at = |ws: &str, op: OperationId| {
                entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{op}", &op.to_string())
            };
            let uri = |op: OperationId| at(&me.ws_id(), op);
            let (status, answer) = w.send(me, "GET", &uri(own), None).await?;
            assert_eq!(status, StatusCode::OK, "GET {} own: {answer}", entry.path);
            assert!(
                leaks(&answer, other).is_empty(),
                "GET {} own: {answer}",
                entry.path
            );
            let (status, answer) = w.send(me, "GET", &uri(theirs), None).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "GET {} theirs: {answer}",
                entry.path
            );
            let (status, none) = w.send(me, "GET", &uri(absent), None).await?;
            assert_eq!(
                status,
                StatusCode::NOT_FOUND,
                "GET {} absent: {none}",
                entry.path
            );
            assert_eq!(
                error_shape(&answer),
                error_shape(&none),
                "GET {}",
                entry.path
            );
            // The cancel of the other side's operation is absent too, and leaves it pending.
            let cancel = format!("{}:cancel", uri(theirs));
            let (status, answer) = w.send(me, "POST", &cancel, None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST {cancel}: {answer}");
            if !entry.path.contains("{ws}") {
                continue;
            }
            // The other side's workspace in the path, with its operation and with the caller's own: an absent
            // workspace, for the read and the cancel.
            let (status, none) = w.send(me, "GET", &at(&absent_ws, own), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "absent workspace: {none}");
            for op in [theirs, own] {
                let path = at(&other.ws_id(), op);
                for (method, uri) in [("GET", path.clone()), ("POST", format!("{path}:cancel"))] {
                    let (status, answer) = w.send(me, method, &uri, None).await?;
                    assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                    assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
                    assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
                }
            }
        }
    }
    assert_eq!(tested, 2, "the operation GETs served");
    // Both sides' operations are still pending, each read in its own scope.
    for s in [&w.a, &w.b] {
        for (scope, op) in [(Some(s.ws), s.ws_op), (None, s.org_op)] {
            let mut tx = match scope {
                Some(ws) => w.db.store.workspace(s.org, ws).await?,
                None => w.db.store.organization(s.org).await?,
            };
            let sql = match scope {
                Some(_) => "SELECT state FROM operations WHERE id = $1",
                None => "SELECT state FROM org_operations WHERE id = $1",
            };
            let state: Option<(String,)> = sqlx::query_as(sql)
                .bind(op.as_uuid())
                .fetch_optional(&mut *tx)
                .await?;
            tx.commit().await?;
            assert_eq!(state, Some(("pending".to_owned(),)), "{op}");
        }
    }
    Ok(())
}

/// An OIDC provider of the other organization, by id: `404` as an absent one to `GET`, `PATCH` and `DELETE`, and
/// unchanged after; each side's list shows only its own, though both name the same issuer (one per issuer is a
/// rule inside an organization).
#[tokio::test]
async fn the_other_organizations_oidc_providers_are_absent() -> TestResult {
    let w = world().await?;
    const LIST: &str = "/api/v1/org/oidc-providers";
    let mut ids = Vec::new();
    for s in [&w.a, &w.b] {
        let body = json!({
            "name": "Okta",
            "issuer": "https://shared.okta.example.com",
            "client_id": "krishiv",
            "client_secret_ref": "env:OIDC",
            "owns_email_domains": false,
        });
        let (status, answer) = w.send(s, "POST", LIST, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{answer}");
        ids.push(answer["id"].as_str().ok_or("an id")?.to_owned());
    }
    let absent = OidcProviderId::from_uuid(Uuid::new_v4()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c)
            != Some(Class::Provider)
        {
            continue;
        }
        tested += 1;
        for (i, (me, _)) in w.pairs().into_iter().enumerate() {
            let (mine, theirs) = (&ids[i], &ids[1 - i]);
            let world_made = OidcProviderId::from_uuid(me.provider).to_string();
            let (status, list) = w.send(me, "GET", LIST, None).await?;
            assert_eq!(status, StatusCode::OK, "{list}");
            let listed: Vec<&str> = list["items"]
                .as_array()
                .ok_or("items")?
                .iter()
                .filter_map(|p| p["id"].as_str())
                .collect();
            assert_eq!(listed, [world_made.as_str(), mine.as_str()], "{list}");
            let uri = |id: &str| entry.path.replace("{provider}", id);
            let (status, own) = w.send(me, "GET", &uri(mine), None).await?;
            assert_eq!(status, StatusCode::OK, "{own}");
            let (status, none) = w.send(me, "GET", &uri(&absent), None).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
            for (method, body) in [
                ("GET", None),
                ("PATCH", Some(json!({"enabled": false}))),
                ("DELETE", None),
            ] {
                let (status, answer) = w.send(me, method, &uri(theirs), body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} theirs: {answer}");
                assert_eq!(error_shape(&answer), error_shape(&none), "{method}");
            }
            // `:test` reaches the provider's issuer: never for another organization's provider.
            let (status, answer) = w
                .send(me, "POST", &format!("{}:test", uri(theirs)), None)
                .await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "POST :test theirs: {answer}");
            assert_eq!(error_shape(&answer), error_shape(&none), ":test");
        }
    }
    assert_eq!(tested, 1, "the provider GET served");
    for (s, id) in [(&w.a, &ids[0]), (&w.b, &ids[1])] {
        let (status, answer) = w.send(s, "GET", &format!("{LIST}/{id}"), None).await?;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(
            (&answer["enabled"], &answer["version"]),
            (&json!(true), &json!(1))
        );
    }
    Ok(())
}

/// An agent of the other organization, by id: `404` as an absent one, to a read, a change, a transfer, a credential
/// and an admission to the caller's own workspace; and neither side's lists hold the other's agent.
#[tokio::test]
async fn the_other_organizations_agents_are_absent() -> TestResult {
    let w = world().await?;
    let absent = ServicePrincipalId::from_uuid(Uuid::new_v4()).to_string();
    let mut agents = Vec::new();
    for (side, name) in [(&w.a, "Agent of a"), (&w.b, "Agent of b")] {
        agents.push((w.agent(side, name).await?, name));
    }
    let [a, b] = [&agents[0], &agents[1]];
    for (me, mine, theirs) in [(&w.a, a, b), (&w.b, b, a)] {
        let owner = json!({"kind": "person", "id": PersonId::from_uuid(me.admin).to_string()});
        let ws = format!("/api/v1/w/{}/agents", me.ws_id());
        let calls = |id: &str| {
            let one = format!("/api/v1/org/agents/{id}");
            [
                ("GET", one.clone(), None),
                ("GET", format!("{one}/credentials"), None),
                (
                    "POST",
                    format!("{one}:transfer"),
                    Some(json!({"owner": owner})),
                ),
                ("POST", ws.clone(), Some(json!({"agent": id}))),
                ("DELETE", format!("{ws}/{id}"), None),
            ]
        };
        for ((method, uri, body), (_, none_uri, none_body)) in
            calls(&theirs.0).into_iter().zip(calls(&absent))
        {
            let (status, answer) = w.send(me, method, &uri, body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
            let (status, none) = w.send(me, method, &none_uri, none_body).await?;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {none_uri}: {none}");
            assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
        }
        for uri in ["/api/v1/org/agents", &ws] {
            let (status, list) = w.send(me, "GET", uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri}: {list}");
            let text = list.to_string();
            assert!(text.contains(&mine.0), "GET {uri}: {list}");
            assert!(
                !text.contains(&theirs.0) && !text.contains(theirs.1),
                "GET {uri}: {list}"
            );
        }
    }
    Ok(())
}

/// A governed tag of the other organization, by id: `404` as an absent one, to a read, a change, its assignments'
/// list, an assignment, an unassignment and a delete, in the caller's own workspace and in the other side's; an assignment names the caller's own table, so the
/// tag alone makes the `404`. The caller's list holds its own tag and not the other side's, and the other side's tag
/// stays.
#[tokio::test]
async fn the_other_organizations_tags_are_absent() -> TestResult {
    let w = world().await?;
    let absent = TagId::from_uuid(Uuid::new_v4()).to_string();
    let mut tags = Vec::new();
    for (side, key) in [(&w.a, "tag_of_a"), (&w.b, "tag_of_b")] {
        let uri = format!("/api/v1/w/{}/tags", side.ws_id());
        let body = json!({"key": key, "allowed_values": ["x"]});
        let (status, made) = w.send(side, "POST", &uri, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "POST {uri}: {made}");
        tags.push((made["id"].as_str().ok_or("a tag id")?.to_owned(), key));
    }
    let [a, b] = [&tags[0], &tags[1]];
    for (me, other, mine, theirs) in [(&w.a, &w.b, a, b), (&w.b, &w.a, b, a)] {
        for ws in [me.ws_id(), other.ws_id()] {
            let calls = |id: &str| {
                let one = format!("/api/v1/w/{ws}/tags/{id}");
                let on = format!("/api/v1/w/{ws}/objects/table/{}/tags/{id}", me.table);
                [
                    ("GET", one.clone(), None),
                    ("PATCH", one.clone(), Some(json!({"description": "taken"}))),
                    ("GET", format!("{one}/assignments"), None),
                    ("PUT", on.clone(), Some(json!({"value": "x"}))),
                    ("DELETE", on, None),
                    ("DELETE", one, None),
                ]
            };
            for ((method, uri, body), (_, none_uri, none_body)) in
                calls(&theirs.0).into_iter().zip(calls(&absent))
            {
                let (status, answer) = w.send(me, method, &uri, body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {answer}");
                let (status, none) = w.send(me, method, &none_uri, none_body).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {none_uri}: {none}");
                assert_eq!(error_shape(&answer), error_shape(&none), "{method} {uri}");
                assert!(leaks(&answer, other).is_empty(), "{method} {uri}: {answer}");
            }
        }
        // The caller's own tag goes on its own table and not on the other side's.
        let on = |table: Uuid| {
            let ws = me.ws_id();
            format!("/api/v1/w/{ws}/objects/table/{table}/tags/{}", mine.0)
        };
        let value = || Some(json!({"value": "x"}));
        let (status, put) = w.send(me, "PUT", &on(me.table), value()).await?;
        assert_eq!(status, StatusCode::OK, "{put}");
        let (status, answer) = w.send(me, "PUT", &on(other.table), value()).await?;
        assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
        assert!(leaks(&answer, other).is_empty(), "{answer}");
        let uri = format!("/api/v1/w/{}/tags", me.ws_id());
        let (status, list) = w.send(me, "GET", &uri, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {uri}: {list}");
        let text = list.to_string();
        assert!(text.contains(&mine.0), "GET {uri}: {list}");
        assert!(
            !text.contains(&theirs.0) && !text.contains(theirs.1),
            "GET {uri}: {list}"
        );
    }
    for (side, (id, key)) in [(&w.a, a), (&w.b, b)] {
        let uri = format!("/api/v1/w/{}/tags/{id}", side.ws_id());
        let (status, tag) = w.send(side, "GET", &uri, None).await?;
        assert_eq!(status, StatusCode::OK, "GET {uri}: {tag}");
        assert_eq!(tag["key"], json!(key), "{tag}");
        assert!(tag.get("description").is_none_or(Value::is_null), "{tag}");
    }
    Ok(())
}

/// Every job and run `GET`: with the caller's own workspace, job and run it answers `200` and shows nothing of the
/// other side; with the other organization's workspace, or its job or run in the caller's own workspace, it answers
/// as an absent one does.
#[tokio::test]
async fn the_other_organizations_jobs_and_runs_are_absent() -> TestResult {
    let w = world().await?;
    let mut made = Vec::new();
    for s in [&w.a, &w.b] {
        let jobs = format!("/api/v1/w/{}/jobs", s.ws_id());
        let body = json!({
            "name": "nightly",
            "definition": {
                "tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}],
                "triggers": [{"kind": "cron", "expression": "0 2 * * *", "time_zone": "UTC"}],
            },
        });
        let (status, job) = w.send(s, "POST", &jobs, Some(body)).await?;
        assert_eq!(status, StatusCode::CREATED, "{job}");
        let job = job["id"].as_str().ok_or("no job id")?.to_owned();
        let (status, run) = w
            .send(s, "POST", &format!("{jobs}/{job}:run"), None)
            .await?;
        assert_eq!(status, StatusCode::ACCEPTED, "{run}");
        made.push((job, run["id"].as_str().ok_or("no run id")?.to_owned()));
    }
    let [a, b] = <[(String, String); 2]>::try_from(made).map_err(|_| "two sides")?;
    let absent_ws = WorkspaceId::from_uuid(Uuid::new_v4()).to_string();
    let absent_job = JobId::from_uuid(Uuid::now_v7()).to_string();
    let absent_run = RunId::from_uuid(Uuid::now_v7()).to_string();
    let mut tested = 0;
    for entry in public_gets() {
        if CLASSES
            .iter()
            .find(|(p, _)| *p == entry.path)
            .map(|(_, c)| *c)
            != Some(Class::Jobs)
        {
            continue;
        }
        tested += 1;
        let query = match entry.path {
            "/api/v1/w/{ws}/jobs/fires" => "?from=2027-01-01T00:00:00Z&to=2027-01-03T00:00:00Z",
            "/api/v1/w/{ws}/jobs/fires/preview" => "?expression=0%202%20*%20*%20*&time_zone=UTC",
            _ => "",
        };
        let by_id = entry.path.contains("{job}") || entry.path.contains("{run}");
        for ((me, other), (mine, theirs)) in w.pairs().into_iter().zip([(&a, &b), (&b, &a)]) {
            let at = |ws: &str, job: &str, run: &str| {
                let path = entry
                    .path
                    .replace("{ws}", ws)
                    .replace("{job}", job)
                    .replace("{run}", run);
                format!("{path}{query}")
            };
            let uri = at(&me.ws_id(), &mine.0, &mine.1);
            let (status, own) = w.send(me, "GET", &uri, None).await?;
            assert_eq!(status, StatusCode::OK, "GET {uri}: {own}");
            assert!(leaks(&own, other).is_empty(), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.0), "GET {uri}: {own}");
            assert!(!own.to_string().contains(&theirs.1), "GET {uri}: {own}");
            let mut absent = vec![(
                at(&other.ws_id(), &theirs.0, &theirs.1),
                at(&absent_ws, &absent_job, &absent_run),
            )];
            if by_id {
                absent.push((
                    at(&me.ws_id(), &theirs.0, &theirs.1),
                    at(&me.ws_id(), &absent_job, &absent_run),
                ));
            }
            for (their_uri, none_uri) in absent {
                let (status, answer) = w.send(me, "GET", &their_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {their_uri}: {answer}");
                assert!(
                    leaks(&answer, other).is_empty(),
                    "GET {their_uri}: {answer}"
                );
                let (status, none) = w.send(me, "GET", &none_uri, None).await?;
                assert_eq!(status, StatusCode::NOT_FOUND, "GET {none_uri}: {none}");
            }
        }
    }
    assert_eq!(tested, 9, "the job and run GETs served");
    Ok(())
}
