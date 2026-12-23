// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What each served operation answers a person who may not use it. One platform is started as `platformd serve` starts
//! it, so the access checker is the mounted one, and every entry of the public listener is called by a plain member
//! of the workspace, a viewer of it, and a person of the organization who is in no workspace. [`ANSWERS`] holds the
//! expected status of each call: an entry without a line fails, so a new route comes with its refusals.
//!
//! Each call names things that exist and has a body the route accepts, and the admin sends the same one last. So a
//! member's 403 or 404 is a refusal, not a mistake in the request.
//!
//! Not here: what a session may do before its second factor and what a token's scope leaves out (`audit_records.rs`
//! and the crates' own tests).

use std::collections::BTreeMap;
use std::error::Error;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use krishiv_platform_api::{Credential, RouteEntry};
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_identity::secret_ref::EnvOrFile;
use krishiv_platform_identity::session::{self, Origin, Stage};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_outbound::Egress;
use krishiv_platform_store::install::{LinkKind, init_identity, mint_link};
use krishiv_platform_store::roles::Role;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::{
    ComputePolicyId, CredentialId, DashboardId, FileWriteHandleId, OidcProviderId, OperationId,
    PersonId, PlatformId as _, ProjectDeploymentId, ProposalId, SavedQueryId, SessionId, TagId,
    TeamId, TokenId, VolumeId, WebhookId, WorkspaceId,
};
use platformd::serve::{ServeConfig, ServeError, public_entries, start};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const CONSOLE_URL: &str = "https://console.krishiv.test";

/// A trust rule any manager of a service principal may make.
fn trust_rule() -> Value {
    json!({
        "provider": "github",
        "claims": {"repository_id": "1", "repository_owner_id": "2", "ref": "refs/heads/main"},
        "scope": "run",
    })
}

/// What each operation answers, by its id: a plain member of the workspace, a viewer of it, a person in no workspace,
/// and the admin of both the workspace and the organization, whose status shows that the request itself was good. (An
/// admin's 412 is the version the walk sends on purpose, so that nothing it still needs is changed or removed. Their
/// 409 is the state of what the walk planted. A 400 or 404 for all four is a route of the caller's own: a passkey or a
/// device request that was never begun, and a token that a console session does not have. The volume file routes are
/// not mounted in this World, so their 404s are the router's own and prove nothing about access: their refusals, with
/// an own-volume positive control, are in `isolation.rs` (`the_other_organizations_volume_files_are_absent`) and
/// `audit_records.rs`.)
const ANSWERS: &[(&str, [u16; 4])] = &[
    ("abort_file_upload", [404, 404, 404, 404]),
    ("add_grants", [403, 403, 404, 200]),
    ("add_member", [403, 403, 404, 201]),
    ("add_org_grants", [403, 403, 403, 200]),
    ("add_passkey_begin", [200, 200, 200, 200]),
    ("add_passkey_finish", [400, 400, 400, 400]),
    ("add_person", [403, 403, 403, 201]),
    ("add_team_member", [403, 403, 403, 201]),
    ("admit_agent", [403, 403, 404, 201]),
    ("approve_device_request", [404, 404, 404, 404]),
    ("assign_tag", [404, 404, 404, 200]),
    ("cancel_operation", [409, 409, 404, 409]),
    ("cancel_org_operation", [403, 403, 403, 409]),
    ("cancel_run", [404, 404, 404, 200]),
    ("cancel_statement", [404, 404, 404, 200]),
    ("complete_file_upload", [404, 404, 404, 404]),
    ("create_agent", [403, 403, 403, 201]),
    ("create_agent_credential", [404, 404, 404, 201]),
    ("create_alert", [403, 403, 404, 201]),
    ("create_alert_rule", [403, 403, 404, 201]),
    ("create_branch", [403, 403, 404, 201]),
    ("create_budget", [403, 403, 404, 201]),
    ("create_compute_policy", [403, 403, 404, 201]),
    ("delete_compute_policy", [403, 403, 404, 404]),
    ("get_compute_policy", [403, 403, 404, 404]),
    ("get_project_deployment", [404, 404, 404, 200]),
    ("get_project_deployment_bundle", [404, 404, 404, 200]),
    ("get_project_target", [404, 404, 404, 200]),
    ("list_compute_policies", [403, 403, 404, 200]),
    ("list_compute_policy_compliance", [403, 403, 404, 200]),
    ("list_project_deployments", [404, 404, 404, 200]),
    ("list_project_targets", [200, 200, 404, 200]),
    ("make_project_suffix", [200, 200, 404, 200]),
    ("plan_project_deployment", [410, 410, 404, 200]),
    ("put_project_bundle", [404, 404, 404, 400]),
    ("update_compute_policy", [403, 403, 404, 404]),
    ("create_catalog", [403, 403, 404, 201]),
    ("change_my_password", [400, 400, 400, 400]),
    ("create_compute", [403, 403, 404, 201]),
    ("create_compute_token", [404, 503, 404, 503]),
    ("create_context_item", [403, 403, 404, 201]),
    // No member of the compute runs, so the admin's answer is `409 STATEMENTS_UNAVAILABLE` (reason `no_member`).
    ("create_statement_token", [404, 409, 404, 409]),
    ("create_dashboard", [403, 403, 404, 201]),
    ("create_job", [403, 403, 404, 201]),
    ("create_my_token", [201, 201, 201, 201]),
    ("create_notebook_session", [400, 400, 404, 400]),
    ("create_notebook_ticket", [400, 400, 404, 400]),
    ("create_oidc_provider", [403, 403, 403, 201]),
    ("create_saved_query", [403, 403, 404, 201]),
    ("create_schema", [404, 403, 404, 201]),
    ("create_service_principal", [403, 403, 403, 201]),
    ("create_service_token", [403, 403, 403, 201]),
    ("create_tag", [403, 403, 404, 201]),
    ("create_team", [403, 403, 403, 201]),
    ("create_trust_rule", [403, 403, 403, 201]),
    ("create_webhook", [403, 403, 404, 400]),
    ("create_workspace", [403, 403, 403, 202]),
    ("deactivate_person", [403, 403, 403, 200]),
    ("deactivate_service_principal", [403, 403, 403, 200]),
    ("decide_client_consent", [400, 400, 400, 400]),
    ("declare_cost_tags", [403, 403, 403, 412]),
    ("delete_agent", [403, 403, 403, 412]),
    ("delete_agent_credential", [404, 404, 404, 204]),
    ("delete_alert", [404, 404, 404, 412]),
    ("delete_alert_rule", [403, 403, 404, 404]),
    ("delete_budget", [403, 403, 404, 412]),
    ("delete_compute", [403, 403, 404, 412]),
    ("delete_context_item", [403, 403, 404, 404]),
    ("delete_dashboard", [404, 404, 404, 404]),
    ("delete_file", [404, 404, 404, 404]),
    ("delete_flag", [403, 403, 403, 404]),
    ("delete_flag_rule", [403, 403, 403, 404]),
    ("delete_job", [404, 404, 404, 412]),
    ("delete_my_credential", [404, 404, 404, 404]),
    ("delete_my_current_token", [400, 400, 400, 400]),
    ("delete_my_session", [404, 404, 404, 204]),
    ("delete_my_token", [404, 404, 404, 204]),
    ("delete_notebook_session", [404, 404, 404, 404]),
    ("delete_oidc_provider", [403, 403, 403, 412]),
    ("delete_saved_query", [404, 404, 404, 404]),
    ("delete_service_principal", [403, 403, 403, 412]),
    ("delete_service_token", [403, 403, 403, 204]),
    ("delete_tag", [404, 404, 404, 204]),
    ("delete_team", [403, 403, 403, 412]),
    ("delete_trust_rule", [403, 403, 403, 204]),
    ("delete_webhook", [403, 403, 404, 404]),
    ("delete_workspace", [403, 403, 403, 412]),
    ("deny_device_request", [404, 404, 404, 404]),
    ("diff_dashboard_versions", [404, 404, 404, 404]),
    ("diff_saved_query_versions", [404, 404, 404, 404]),
    ("discard_branch", [403, 403, 404, 202]),
    ("drop_catalog", [404, 403, 404, 412]),
    ("drop_object", [404, 404, 404, 412]),
    ("drop_schema", [404, 404, 404, 412]),
    // The alert's saved query names a compute that its user stopped.
    ("evaluate_alert", [404, 404, 404, 409]),
    ("explain_access", [403, 403, 404, 200]),
    ("get_agent", [404, 404, 404, 200]),
    ("get_alert", [404, 404, 404, 200]),
    ("get_alert_rule", [404, 404, 404, 404]),
    ("get_audit_record", [404, 404, 404, 404]),
    ("get_branch", [200, 200, 404, 200]),
    ("get_budget", [404, 404, 404, 200]),
    ("get_budget_status", [404, 404, 404, 200]),
    ("get_catalog", [404, 200, 404, 200]),
    ("get_client_consent", [400, 400, 400, 400]),
    ("get_compute", [200, 200, 404, 200]),
    ("get_cost_tags", [200, 200, 200, 200]),
    ("get_dashboard", [404, 404, 404, 404]),
    ("get_dashboard_version", [404, 404, 404, 404]),
    ("get_device_request", [404, 404, 404, 404]),
    ("get_file_upload", [404, 404, 404, 404]),
    ("get_flag", [403, 403, 403, 404]),
    ("get_home", [200, 200, 404, 200]),
    ("get_job", [404, 404, 404, 200]),
    ("get_me", [200, 200, 200, 200]),
    ("get_my_capabilities", [200, 200, 404, 200]),
    ("get_notebook_presence", [404, 404, 404, 404]),
    ("get_notebook_session", [404, 404, 404, 404]),
    ("get_object", [404, 404, 404, 200]),
    ("get_oidc_provider", [403, 403, 403, 200]),
    ("get_operation", [200, 200, 404, 200]),
    ("get_org_audit_record", [403, 403, 403, 404]),
    ("get_org_operation", [403, 403, 403, 200]),
    ("get_org_setting", [403, 403, 403, 200]),
    ("get_organization", [200, 200, 200, 200]),
    ("get_organization_quotas", [200, 200, 200, 200]),
    ("get_person", [403, 403, 403, 200]),
    ("get_proposal", [404, 404, 404, 200]),
    ("get_query", [404, 404, 404, 200]),
    ("get_run", [404, 404, 404, 200]),
    ("get_saved_query", [404, 404, 404, 404]),
    ("get_saved_query_version", [404, 404, 404, 404]),
    ("get_schema", [404, 404, 404, 200]),
    ("get_service_principal", [403, 403, 403, 200]),
    ("get_statement", [404, 404, 404, 200]),
    ("get_statement_result", [404, 404, 404, 409]),
    ("get_system_health", [403, 403, 403, 200]),
    ("get_table_stats", [404, 404, 404, 200]),
    ("get_tag", [404, 404, 404, 200]),
    ("get_team", [403, 403, 403, 200]),
    ("get_usage", [200, 200, 404, 200]),
    ("get_webhook", [403, 403, 404, 404]),
    ("get_workspace", [200, 200, 404, 200]),
    ("get_workspace_flags", [200, 200, 404, 200]),
    ("get_workspace_health", [200, 200, 404, 200]),
    ("get_workspace_setting", [200, 200, 404, 200]),
    ("install_samples", [403, 403, 404, 202]),
    ("list_agent_credentials", [404, 404, 404, 200]),
    ("list_agents", [200, 200, 200, 200]),
    ("list_alert_evaluations", [404, 404, 404, 200]),
    ("list_alert_rules", [200, 200, 404, 200]),
    ("list_alerts", [200, 200, 404, 200]),
    ("list_branches", [200, 200, 404, 200]),
    ("list_budgets", [200, 200, 404, 200]),
    ("list_catalogs", [200, 200, 404, 200]),
    ("list_compute_auto_decisions", [200, 200, 404, 200]),
    ("list_compute_sizes", [200, 200, 404, 200]),
    ("list_computes", [200, 200, 404, 200]),
    ("list_context_items", [200, 200, 404, 200]),
    ("list_dashboard_versions", [404, 404, 404, 404]),
    ("list_dashboards", [200, 200, 404, 200]),
    ("list_dropped", [200, 200, 404, 200]),
    ("list_file_versions", [404, 404, 404, 404]),
    ("list_files", [404, 404, 404, 404]),
    ("list_flags", [403, 403, 403, 200]),
    ("list_grants", [200, 200, 404, 200]),
    ("list_job_fires", [200, 200, 404, 200]),
    ("list_job_versions", [404, 404, 404, 200]),
    ("list_jobs", [200, 200, 404, 200]),
    ("list_kernels", [200, 200, 404, 200]),
    ("list_members", [403, 403, 404, 200]),
    ("list_my_credentials", [200, 200, 200, 200]),
    ("list_my_sessions", [200, 200, 200, 200]),
    ("list_my_tokens", [200, 200, 200, 200]),
    ("list_objects", [404, 404, 404, 200]),
    ("list_oidc_providers", [403, 403, 403, 200]),
    ("list_org_grants", [403, 403, 403, 200]),
    ("list_org_role_bindings", [403, 403, 403, 200]),
    ("list_people", [403, 403, 403, 200]),
    ("list_person_owned", [403, 403, 403, 200]),
    ("list_proposals", [200, 200, 404, 200]),
    ("list_queries", [200, 200, 404, 200]),
    ("list_role_bindings", [403, 403, 404, 200]),
    ("list_run_events", [404, 404, 404, 200]),
    ("list_run_tasks", [404, 404, 404, 200]),
    ("list_runs", [200, 200, 404, 200]),
    ("list_saved_queries", [200, 200, 404, 200]),
    ("list_saved_query_versions", [404, 404, 404, 404]),
    ("list_schemas", [404, 200, 404, 200]),
    ("list_service_principals", [403, 403, 403, 200]),
    ("list_service_tokens", [403, 403, 403, 200]),
    ("list_shared", [200, 200, 404, 200]),
    ("list_table_commits", [404, 404, 404, 200]),
    ("list_tag_assignments", [404, 404, 404, 200]),
    ("list_tags", [200, 200, 404, 200]),
    ("list_team_members", [403, 403, 403, 200]),
    ("list_teams", [403, 403, 403, 200]),
    ("list_trust_rules", [403, 403, 403, 200]),
    ("list_webhook_deliveries", [403, 403, 404, 404]),
    ("list_webhooks", [403, 403, 404, 200]),
    ("list_workspace_agents", [200, 200, 404, 200]),
    ("list_workspaces", [200, 200, 200, 200]),
    ("lookup_name", [404, 404, 404, 200]),
    ("move_file", [404, 404, 404, 404]),
    ("mute_table_stats", [404, 404, 404, 200]),
    ("patch_catalog", [404, 403, 404, 412]),
    ("patch_object", [404, 404, 404, 412]),
    ("patch_schema", [404, 404, 404, 412]),
    ("pause_job", [404, 404, 404, 200]),
    ("preview_job_fires", [200, 200, 404, 200]),
    ("purge_catalog", [404, 404, 404, 202]),
    ("purge_object", [404, 404, 404, 202]),
    ("purge_schema", [404, 404, 404, 202]),
    ("reactivate_person", [403, 403, 403, 200]),
    ("reactivate_service_principal", [403, 403, 403, 200]),
    ("read_file", [404, 404, 404, 404]),
    ("regenerate_my_recovery_codes", [409, 409, 409, 409]),
    ("reinvite_person", [403, 403, 403, 200]),
    ("release_notebook_presence", [404, 404, 404, 404]),
    ("remove_agent", [403, 403, 404, 204]),
    ("remove_grants", [403, 403, 404, 204]),
    ("remove_member", [403, 403, 404, 204]),
    ("remove_org_grants", [403, 403, 403, 204]),
    ("remove_team_member", [403, 403, 403, 204]),
    ("rename_my_credential", [404, 404, 404, 404]),
    ("rename_object", [404, 404, 404, 412]),
    ("reset_person_credentials", [403, 403, 403, 409]),
    ("resize_compute", [403, 403, 404, 202]),
    ("repair_run", [404, 404, 404, 202]),
    ("restart_compute", [403, 403, 404, 409]),
    ("restore_file", [404, 404, 404, 404]),
    ("restore_dashboard", [404, 404, 404, 404]),
    ("restore_saved_query", [404, 404, 404, 404]),
    ("restore_workspace", [403, 403, 403, 200]),
    ("resume_agent", [404, 404, 404, 200]),
    ("resume_job", [404, 404, 404, 200]),
    ("retry_workspace", [403, 403, 403, 409]),
    ("revoke_my_sessions", [204, 204, 204, 204]),
    ("revoke_person_sessions", [403, 403, 403, 204]),
    ("run_dashboard", [404, 404, 404, 404]),
    ("run_job", [404, 404, 404, 202]),
    ("run_statement", [404, 200, 404, 200]),
    ("search_audit", [200, 200, 404, 200]),
    ("search_org_audit", [403, 403, 403, 200]),
    ("set_flag_rule", [403, 403, 403, 404]),
    ("set_org_role_binding", [403, 403, 403, 200]),
    ("set_org_setting", [403, 403, 403, 412]),
    ("set_organization_quotas", [403, 403, 403, 412]),
    ("set_role_binding", [403, 403, 404, 200]),
    ("set_workspace_setting", [403, 403, 404, 412]),
    ("start_compute", [403, 202, 404, 202]),
    ("start_file_upload", [404, 404, 404, 404]),
    ("stop_compute", [403, 403, 404, 202]),
    ("stop_kernel", [404, 404, 404, 404]),
    ("suspend_agent", [404, 404, 404, 200]),
    ("switch_notebook_compute", [400, 400, 404, 400]),
    ("test_oidc_provider", [403, 403, 403, 200]),
    ("transfer_agent", [403, 403, 403, 200]),
    ("unassign_tag", [404, 404, 404, 204]),
    ("undrop_catalog", [404, 404, 404, 200]),
    ("undrop_object", [404, 404, 404, 200]),
    ("undrop_schema", [404, 404, 404, 200]),
    ("unmute_table_stats", [404, 404, 404, 200]),
    ("update_agent", [404, 404, 404, 412]),
    ("update_alert", [404, 404, 404, 412]),
    ("update_alert_rule", [403, 403, 404, 404]),
    ("update_budget", [403, 403, 404, 412]),
    ("update_compute", [403, 403, 404, 412]),
    ("update_context_item", [403, 403, 404, 404]),
    ("update_dashboard", [404, 404, 404, 404]),
    ("update_flag", [403, 403, 403, 404]),
    ("update_job", [404, 404, 404, 412]),
    ("update_me", [412, 412, 412, 412]),
    ("update_oidc_provider", [403, 403, 403, 412]),
    ("update_organization", [403, 403, 403, 412]),
    ("update_person", [403, 403, 403, 412]),
    ("update_saved_query", [404, 404, 404, 404]),
    ("update_service_principal", [403, 403, 403, 412]),
    ("update_tag", [404, 404, 404, 200]),
    ("update_team", [403, 403, 403, 412]),
    ("update_webhook", [403, 403, 404, 404]),
    ("accept_proposal", [403, 403, 404, 200]),
    ("reject_proposal", [403, 403, 404, 200]),
    ("withdraw_proposal", [404, 404, 404, 200]),
    ("update_workspace", [403, 403, 404, 412]),
];

/// The lists that answer these callers (by their place in [`ANSWERS`]) with nothing, and the admin with something.
const EMPTY: &[(&str, &[usize])] = &[
    ("list_alerts", &[0, 1]),
    ("list_budgets", &[0, 1]),
    ("list_catalogs", &[0]),
    ("list_dropped", &[0, 1]),
    ("list_queries", &[0, 1]),
    ("list_schemas", &[1]),
    ("list_workspaces", &[2]),
];

/// The served operations that need a caller, by their id.
fn operations() -> Result<BTreeMap<&'static str, &'static RouteEntry>, String> {
    let mut all = BTreeMap::new();
    for entry in public_entries() {
        if matches!(entry.credential, Credential::Public) {
            continue;
        }
        let doc = entry
            .doc
            .ok_or_else(|| format!("{} has no operation id", entry.path))?;
        if all.insert(doc.operation_id, entry).is_some() {
            return Err(format!("two operations are called {}", doc.operation_id));
        }
    }
    Ok(all)
}

/// A served platform with one workspace, its admin, and the things the calls name.
struct World {
    db: TestDb,
    org: Uuid,
    admin: Uuid,
    ws: Uuid,
    public: SocketAddr,
    stop: oneshot::Sender<()>,
    task: JoinHandle<Result<(), ServeError>>,
    calls: AtomicU32,
    /// The value of a path parameter, by `<operation id>.<parameter>` or, for every other operation, by `<parameter>`.
    named: BTreeMap<String, String>,
}

impl World {
    async fn new() -> Result<Self, Box<dyn Error>> {
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        let identity = init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        let link = mint_link(&mut tx, identity.org_id, LinkKind::Setup).await?;
        tx.commit().await?;
        let made = redeem(
            &db.store,
            &SetupRequest {
                code: &link.secret,
                organization: Some("Acme"),
                name: "Asha Rao",
                email: "asha@example.com",
                password: "a long enough password",
            },
        )
        .await?;
        let (org, admin) = (made.org_id, made.principal_id);
        let ws = made
            .workspace_id
            .ok_or("setup makes the default workspace")?;
        made.tx.commit().await?;
        let any: SocketAddr = "127.0.0.1:0".parse()?;
        let started = start(&ServeConfig {
            app: db.options(Role::App),
            cross_org: db.options(Role::CrossOrg),
            position: db.options(Role::Position),
            housekeeping: db.options(Role::Housekeeping),
            public: any,
            ops: any,
            object_store: None,
            console_dir: None,
            forwarded: None,
            console_url: CONSOLE_URL.to_owned(),
            programs_socket: None,
            compute_internal: None,
            authority_dir: None,
            computes: None,
            admission: Admission::default(),
            storage_root: None,
            samples_dir: None,
            egress: Egress::default(),
            oidc_secrets: EnvOrFile::env_only(),
        })
        .await?;
        let public = started.public_addr()?;
        let (stop, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(started.run(async move {
            let _ = stopped.await;
        }));
        Ok(Self {
            db,
            org,
            admin,
            ws,
            public,
            stop,
            task,
            calls: AtomicU32::new(0),
            named: BTreeMap::new(),
        })
    }

    async fn stop(self) -> TestResult {
        let _ = self.stop.send(());
        tokio::time::timeout(Duration::from_secs(30), self.task).await???;
        Ok(())
    }

    fn name(&mut self, key: &str, value: impl ToString) {
        self.named.insert(key.to_owned(), value.to_string());
    }

    /// One id, from a statement on the organization `$1`, the workspace `$2` and the admin `$3`.
    async fn plant(&self, sql: &str) -> Result<Uuid, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.org)
            .bind(self.ws)
            .bind(self.admin)
            .fetch_one(&mut admin)
            .await?)
    }

    /// A person of the organization, in no workspace.
    async fn person(&self, name: &str) -> Result<Uuid, Box<dyn Error>> {
        self.plant(&format!(
            "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key, state) \
             SELECT $1, gen_random_uuid(), 'person', '{name}', '{name}', '{name}@example.com', '{name}@example.com', \
                    'active' WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING id"
        ))
        .await
    }

    /// A new member of the workspace, with `role` or none.
    async fn member(&self, name: &str, role: Option<&str>) -> Result<Uuid, Box<dyn Error>> {
        let id = self.person(name).await?;
        self.plant(&format!(
            "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) \
             VALUES ($1, $2, '{id}', $3) RETURNING principal_id"
        ))
        .await?;
        if let Some(role) = role {
            self.plant(&format!(
                "INSERT INTO role_bindings (org_id, workspace_id, principal_id, role, bound_by) \
                 VALUES ($1, $2, '{id}', '{role}', $3) RETURNING principal_id"
            ))
            .await?;
        }
        Ok(id)
    }

    /// The text of a new full session of `principal`.
    async fn session(&self, principal: Uuid) -> Result<String, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        let origin = Origin {
            client: None,
            address: None,
        };
        let opened = session::open(&mut tx, self.org, principal, Stage::Full, &origin).await?;
        tx.commit().await?;
        Ok(opened.text.expose().to_owned())
    }

    /// The id of a new personal token of `principal`.
    async fn token(&self, principal: Uuid) -> Result<Uuid, Box<dyn Error>> {
        let mut tx = self.db.store.organization(self.org).await?;
        token::create(
            &mut tx,
            self.org,
            &NewRow {
                kind: TokenKind::Personal,
                principal_id: principal,
                name: "walk",
                scope: TokenScope::Write,
                expiry: Expiry::Longest,
                workspaces: &[],
            },
        )
        .await?
        .map_err(|r| format!("the token is made: {r:?}"))?;
        tx.commit().await?;
        self.plant(&format!(
            "SELECT id FROM api_tokens WHERE org_id = $1 AND principal_id = '{principal}' \
             AND $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL"
        ))
        .await
    }

    /// One request in the session `who`: the status and the body.
    async fn send(
        &self,
        method: &str,
        path: &str,
        who: &str,
        extra: &str,
        body: &Value,
    ) -> Result<(u16, Value), Box<dyn Error>> {
        let call = self.calls.fetch_add(1, Ordering::Relaxed);
        let key = if method == "POST" {
            format!("Idempotency-Key: call-{call}\r\n")
        } else {
            String::new()
        };
        let body = match body {
            Value::Null => String::new(),
            body => body.to_string(),
        };
        let mut stream = TcpStream::connect(self.public).await?;
        stream
            .write_all(
                format!(
                    "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n\
                     Content-Length: {}\r\nConnection: close\r\nCookie: {}={who}\r\n\
                     Origin: {CONSOLE_URL}\r\nX-Krishiv-Csrf: 1\r\n{key}{extra}\r\n{body}",
                    body.len(),
                    session::COOKIE
                )
                .as_bytes(),
            )
            .await?;
        let mut answer = String::new();
        tokio::time::timeout(Duration::from_secs(30), stream.read_to_string(&mut answer)).await??;
        let (head, body) = answer.split_once("\r\n\r\n").ok_or("no head")?;
        let status = head.split(' ').nth(1).ok_or("no status line")?.parse()?;
        Ok((status, serde_json::from_str(body).unwrap_or(Value::Null)))
    }

    /// What the admin makes with a call that must succeed.
    async fn make(&self, who: &str, path: &str, body: Value) -> Result<Value, Box<dyn Error>> {
        let path = path.replace("{ws}", &WorkspaceId::from_uuid(self.ws).to_string());
        let (status, made) = self
            .send("POST", &format!("/api/v1{path}"), who, "", &body)
            .await?;
        if !(200..300).contains(&status) {
            return Err(format!("POST {path}: {status} {made}").into());
        }
        Ok(made)
    }

    /// What each of `operations` answers the session `who`, called one after another.
    async fn walk(
        &self,
        who: &str,
        operations: &[(&'static str, &'static RouteEntry)],
    ) -> Result<Vec<(u16, Value)>, Box<dyn Error>> {
        let mut answers = Vec::with_capacity(operations.len());
        for (id, entry) in operations {
            let path = self.path(id, entry)? + &self.query(id);
            let method = entry.method.as_str();
            let answer = self
                .send(method, &path, who, "If-Match: \"99\"\r\n", &self.body(id))
                .await?;
            answers.push(answer);
        }
        Ok(answers)
    }

    /// The path of `entry` with everything it names.
    fn path(&self, operation: &str, entry: &RouteEntry) -> Result<String, Box<dyn Error>> {
        let mut out = String::new();
        let mut rest = entry.path;
        while let Some((before, after)) = rest.split_once('{') {
            let (name, tail) = after.split_once('}').ok_or("an open parameter")?;
            let value = self
                .named
                .get(&format!("{operation}.{name}"))
                .or_else(|| self.named.get(name))
                .ok_or_else(|| format!("{operation}: nothing to put for {{{name}}}"))?;
            out.push_str(before);
            out.push_str(value);
            rest = tail;
        }
        Ok(out + rest)
    }

    /// Makes one of everything the paths name, all of it the admin's.
    async fn fill(&mut self, boss: &str, token: Uuid) -> TestResult {
        let trash = "now(), now() + interval '7 days'";
        let catalog = |name: &str, gone: &str| {
            format!(
                "INSERT INTO catalogs (org_id, workspace_id, id, name, name_key, kind, owner_id, created_by, \
                 deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{name}', '{name}', 'managed', $3, $3, {gone}) RETURNING id"
            )
        };
        let schema = |catalog: Uuid, name: &str, gone: &str| {
            format!(
                "INSERT INTO schemas (org_id, workspace_id, id, catalog_id, name, name_key, owner_id, created_by, \
                 deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{catalog}', '{name}', '{name}', $3, $3, {gone}) RETURNING id"
            )
        };
        let object = |schema: Uuid, name: &str, gone: &str| {
            format!(
                "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                 created_by, deleted_at, purge_after) \
                 VALUES ($1, $2, gen_random_uuid(), '{schema}', 'table', 'relation', '{name}', '{name}', $3, $3, \
                 {gone}) RETURNING id"
            )
        };
        let cat = self.plant(&catalog("main", "NULL, NULL")).await?;
        let sch = self.plant(&schema(cat, "sales", "NULL, NULL")).await?;
        let table = self.plant(&object(sch, "orders", "NULL, NULL")).await?;
        self.plant(&format!(
            "INSERT INTO tables (org_id, workspace_id, object_id, format, location, managed, created_by) \
             VALUES ($1, $2, '{table}', 'iceberg', 's3://b/orders', true, $3) RETURNING object_id"
        ))
        .await?;
        self.name("cat", cat);
        self.name("sch", sch);
        self.name("id", table);
        for verb in ["purge", "undrop"] {
            let id = self.plant(&catalog(&format!("{verb}_c"), trash)).await?;
            self.name(&format!("{verb}_catalog.cat"), id);
            let id = self
                .plant(&schema(cat, &format!("{verb}_s"), trash))
                .await?;
            self.name(&format!("{verb}_schema.sch"), id);
            let id = self
                .plant(&object(sch, &format!("{verb}_o"), trash))
                .await?;
            self.name(&format!("{verb}_object.id"), id);
        }

        let ws = WorkspaceId::from_uuid(self.ws).to_string();
        self.name("ws", &ws);
        self.name(
            "record",
            "aud_20261212_00000000-0000-0000-0000-000000000000",
        );
        self.name("key", "run_code");
        self.name("vol", VolumeId::from_uuid(Uuid::new_v4()));
        self.name("path", "data/a.csv");
        self.name("handle", FileWriteHandleId::from_uuid(Uuid::new_v4()));
        self.name("flag", "old.flag");
        self.name("scope", "workspace");
        self.name("scope_id", &ws);
        self.name("kernel", "kernel-1");
        self.name("file", "analysis.ipynb");
        let dropped = self
            .plant(
                "WITH label AS (INSERT INTO endpoint_labels (region, label) VALUES ('eu-1', 'dropped') RETURNING label) \
                 INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region, state, created_by, \
                 deleted_at, purge_after) \
                 SELECT $1, gen_random_uuid(), 'dropped', 'dropped', label, 'eu-1', 'deleting', $3, now(), \
                 now() + interval '7 days' FROM label WHERE $2::uuid IS NOT NULL RETURNING id",
            )
            .await?;
        self.name("restore_workspace.ws", WorkspaceId::from_uuid(dropped));
        let compute = self
            .make(
                boss,
                "/w/{ws}/computes",
                json!({"name": "etl", "size": "XS"}),
            )
            .await?;
        self.name("compute", "etl");
        // The statement token's path names the compute by its id only.
        let compute = compute["id"].as_str().ok_or("a compute without an id")?;
        self.name("create_statement_token.compute", compute);
        let branch = self
            .make(
                boss,
                "/w/{ws}/branches",
                json!({"name": "fixture", "scope": "workspace"}),
            )
            .await?;
        self.name(
            "branch",
            branch["id"].as_str().ok_or("a branch with no id")?,
        );
        let ran = self
            .make(
                boss,
                "/w/{ws}/statements",
                json!({"compute": "etl", "text": "SELECT 1", "wait_timeout": 0}),
            )
            .await?;
        self.name(
            "statement",
            ran["id"].as_str().ok_or_else(|| ran.to_string())?,
        );
        let admin = PersonId::from_uuid(self.admin).to_string();
        self.plant(&format!(
            "WITH made AS (INSERT INTO query_history (org_id, workspace_id, compute_id, compute_name, session_id, \
             query_id, ended_at, member_id, principal_id, principal_name, principal_kind, state, wall_ns, seq, \
             ended_by) \
             SELECT $1, $2, id::text, 'etl', 's', 'q1', now(), 'm', '{admin}', 'Asha Rao', 'person', 'finished', 1, 1, \
             'engine' FROM computes WHERE org_id = $1 AND workspace_id = $2 RETURNING 1) \
             SELECT $3::uuid FROM made"
        ))
        .await?;
        self.name("query_id", "q1");
        let operation = self
            .plant(
                "INSERT INTO operations (org_id, workspace_id, id, kind, target_type, target_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'walk', 'workspace', $2, $3) RETURNING id",
            )
            .await?;
        self.name("op", OperationId::from_uuid(operation));
        let made = self
            .make(
                boss,
                "/w/{ws}/budgets",
                json!({"name": "all", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100}),
            )
            .await?;
        self.name(
            "budget",
            made["id"].as_str().ok_or_else(|| made.to_string())?,
        );
        // A governed tag of the admin's: the member and the viewer have no `USE` on it.
        let tag = self
            .plant(
                "INSERT INTO tags (org_id, workspace_id, id, key, key_norm, owner_id, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'planted', 'planted', $3, $3) RETURNING id",
            )
            .await?;
        self.name("tag", TagId::from_uuid(tag));
        // The kind word of a tag assignment's path; `{id}` is the table above.
        self.name("type", "table");
        // A refusal comes before the lookup, so a webhook that is not there is as good as one that is.
        self.name("webhook", WebhookId::from_uuid(Uuid::new_v4()));
        self.name("policy", ComputePolicyId::from_uuid(Uuid::new_v4()));
        // As a webhook: a context item that is not there.
        self.name("item", Uuid::new_v4());
        // The same for a dashboard, a saved query and the number of one of their versions.
        self.name("dashboard", DashboardId::from_uuid(Uuid::new_v4()));
        self.name("saved_query", SavedQueryId::from_uuid(Uuid::new_v4()));
        self.name("number", 1);
        self.alert(boss).await?;
        // A job and a run of it, so that a refusal is not a missing job.
        self.make(
            boss,
            "/w/{ws}/jobs",
            json!({
                "name": "daily",
                "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]}
            }),
        )
        .await?;
        self.name("job", "daily");
        let queued = self.make(boss, "/w/{ws}/jobs/daily:run", json!({})).await?;
        self.name(
            "run",
            queued["id"].as_str().ok_or_else(|| queued.to_string())?,
        );
        self.project().await?;
        // As a webhook: a rule that is not there.
        self.name("rule", krishiv_platform_records::alerts::new_rule_id());
        let operation = self
            .plant(
                "INSERT INTO org_operations (org_id, id, kind, target_type, target_id, created_by) \
                 VALUES ($1, gen_random_uuid(), 'walk', 'workspace', $2, $3) RETURNING id",
            )
            .await?;
        for id in ["get_org_operation.op", "cancel_org_operation.op"] {
            self.name(id, OperationId::from_uuid(operation));
        }

        // The admin's own proposals, one for each call that ends one: nobody else sees them, as they are not ones
        // that need `manage` on the workspace.
        for key in [
            "proposal",
            "accept_proposal.proposal",
            "reject_proposal.proposal",
            "withdraw_proposal.proposal",
        ] {
            let proposal = self
                .plant(&format!(
                    "INSERT INTO proposals (org_id, workspace_id, id, kind, proposer_id, proposer_name, source, \
                     summary, target, object_type, object_id, verb, payload, payload_sha256, payload_bytes, \
                     expires_at) \
                     VALUES ($1, $2, gen_random_uuid(), 'api', $3, 'Asha Rao', 'mcp', '{key}', 'start_compute', \
                     'workspace', '{ws}', 'use', '{{}}', decode(repeat('00', 32), 'hex'), 2, \
                     now() + interval '1 day') RETURNING id"
                ))
                .await?;
            self.name(key, ProposalId::from_uuid(proposal));
        }
        let person = PersonId::from_uuid(self.member("target", None).await?);
        self.name("person", person);
        self.name("principal", person);
        let other = PersonId::from_uuid(self.person("other").await?);
        self.name("other", other);
        let provider = self
            .plant(
                "INSERT INTO oidc_providers (org_id, id, name, issuer, client_id, client_secret_ref) \
                 SELECT $1, gen_random_uuid(), 'Corp', 'https://idp.example.com', 'krishiv', 'env:WALK' \
                 WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL RETURNING id",
            )
            .await?;
        self.name("provider", OidcProviderId::from_uuid(provider));
        // Two, because the admin deactivates the first, which revokes its tokens.
        let mut service = String::new();
        for (key, name) in [
            ("service_principal", "loader"),
            ("delete_service_token.service_principal", "reader"),
        ] {
            let made = self
                .make(boss, "/org/service-principals", json!({"name": name}))
                .await?;
            made["id"].as_str().ok_or("no id")?.clone_into(&mut service);
            self.name(key, &service);
        }
        let made = self
            .make(
                boss,
                &format!("/org/service-principals/{service}/tokens"),
                json!({"name": "ci"}),
            )
            .await?;
        // The second one keeps its rules: the first is deactivated during the walk.
        self.name("create_trust_rule.service_principal", &service);
        self.name("delete_trust_rule.service_principal", &service);
        let rule = self
            .make(
                boss,
                &format!("/org/service-principals/{service}/trust-rules"),
                trust_rule(),
            )
            .await?;
        self.name(
            "rule",
            rule["rule"]["id"]
                .as_str()
                .ok_or_else(|| rule.to_string())?,
        );
        self.name(
            "delete_service_token.token",
            made["id"]
                .as_str()
                .or(made["token"]["id"].as_str())
                .ok_or_else(|| made.to_string())?,
        );
        let made = self
            .make(boss, "/org/teams", json!({"name": "data"}))
            .await?;
        let team = made["id"].as_str().ok_or("no id")?.to_owned();
        self.make(
            boss,
            &format!("/org/teams/{team}/members"),
            json!({"principal": person.to_string()}),
        )
        .await?;
        self.name("team", &team);
        let _: TeamId = team.parse()?;
        let admin = PersonId::from_uuid(self.admin).to_string();
        let made = self
            .make(
                boss,
                "/org/agents",
                json!({"name": "walker", "owner": {"kind": "person", "id": admin}, "purpose": "Walk"}),
            )
            .await?;
        let agent = made["id"].as_str().ok_or("no id")?.to_owned();
        self.name("agent", &agent);
        let made = self
            .make(boss, &format!("/org/agents/{agent}/credentials"), json!({}))
            .await?;
        self.name(
            "delete_agent_credential.credential",
            made["id"].as_str().ok_or_else(|| made.to_string())?,
        );

        self.session(self.admin).await?;
        let session = self
            .plant(
                "SELECT id FROM sessions WHERE org_id = $1 AND principal_id = $3 AND $2::uuid IS NOT NULL \
                 ORDER BY created_at DESC LIMIT 1",
            )
            .await?;
        self.name("session", SessionId::from_uuid(session));
        self.name("token", TokenId::from_uuid(token));
        self.name("user_code", "BCDF-GHJK");
        // No one's credential: the routes are the caller's own.
        self.name("credential", CredentialId::from_uuid(Uuid::new_v4()));
        self.name("get_org_setting.key", "session.idle_minutes");
        self.name("set_org_setting.key", "session.idle_minutes");
        Ok(())
    }

    /// The admin's alert, on a saved query whose compute its user stopped: that compute does not start for a statement,
    /// so evaluating the alert is refused at once instead of waiting for a member that never comes.
    async fn alert(&mut self, boss: &str) -> TestResult {
        self.make(
            boss,
            "/w/{ws}/computes",
            json!({"name": "off", "size": "XS"}),
        )
        .await?;
        for act in ["start", "stop"] {
            self.make(boss, &format!("/w/{{ws}}/computes/off:{act}"), Value::Null)
                .await?;
        }
        let document =
            json!({"version": 1, "title": "Orders", "sql": "SELECT 1", "compute": "off"});
        self.make(
            boss,
            "/w/{ws}/saved-queries",
            json!({"name": "orders", "document": document}),
        )
        .await?;
        let made = self.make(boss, "/w/{ws}/alerts", alert("few")).await?;
        self.name("alert", made["id"].as_str().ok_or("an alert with no id")?);
        Ok(())
    }

    /// The admin's project `sales`, with a deployment of its target `prod` and an upload of the admin's to plan.
    async fn project(&mut self) -> TestResult {
        // The bytes of no tar: its hash only has to name the upload.
        let hash = "decode(repeat('11', 32), 'hex')";
        self.plant(&format!(
            "INSERT INTO project_blobs (org_id, workspace_id, hash, bytes, size) \
             VALUES ($1, $2, {hash}, 'tar'::bytea, 3) RETURNING $3::uuid"
        ))
        .await?;
        self.plant(&format!(
            "INSERT INTO project_bundles (org_id, workspace_id, id, project_name, uploaded_by, hash) \
             VALUES ($1, $2, gen_random_uuid(), 'sales', $3, {hash}) RETURNING id"
        ))
        .await?;
        let project = self
            .plant(
                "INSERT INTO projects (org_id, workspace_id, id, name, created_by) \
                 VALUES ($1, $2, gen_random_uuid(), 'sales', $3) RETURNING id",
            )
            .await?;
        let name = self
            .plant(&format!(
                "INSERT INTO project_target_names (org_id, workspace_id, id, project_id, name, per_person, \
                                                   created_by) \
                 VALUES ($1, $2, gen_random_uuid(), '{project}', 'prod', false, $3) RETURNING id"
            ))
            .await?;
        let target = self
            .plant(&format!(
                "INSERT INTO project_targets (org_id, workspace_id, id, target_name_id, per_person, owner_id) \
                 VALUES ($1, $2, gen_random_uuid(), '{name}', false, $3) RETURNING id"
            ))
            .await?;
        let deployment = self
            .plant(&format!(
                "INSERT INTO project_deployments (org_id, workspace_id, id, target_id, deployed_by, bundle_hash, \
                                                  resolved_hash, outcome, ended_at) \
                 VALUES ($1, $2, gen_random_uuid(), '{target}', $3, {hash}, {hash}, 'done', now()) RETURNING id"
            ))
            .await?;
        self.name("project", "sales");
        self.name("target", "prod");
        self.name("deployment", ProjectDeploymentId::from_uuid(deployment));
        self.name(
            "put_project_bundle.version",
            format!("sha256%3A{}", "11".repeat(32)),
        );
        Ok(())
    }

    /// The query a call needs.
    fn query(&self, operation: &str) -> String {
        match operation {
            "list_grants" => format!("?object=workspace/{}", self.named["ws"]),
            "list_org_grants" => format!("?object=team/{}", self.named["team"]),
            "list_shared" => "?direction=with_me".to_owned(),
            "diff_dashboard_versions" | "diff_saved_query_versions" => "?from=1&to=2".to_owned(),
            "lookup_name" => "?name=main.sales.orders".to_owned(),
            "list_job_fires" => "?from=2030-01-01T00:00:00Z&to=2030-01-02T00:00:00Z".to_owned(),
            "preview_job_fires" => "?expression=0%202%20%2A%20%2A%20%2A&time_zone=UTC".to_owned(),
            _ => String::new(),
        }
    }

    /// The body of a call, as the route accepts it.
    fn body(&self, operation: &str) -> Value {
        let ws = format!("workspace/{}", self.named["ws"]);
        let person = &self.named["person"];
        let team = format!("team/{}", self.named["team"]);
        match operation {
            "add_org_grants" | "remove_org_grants" => {
                json!({"object": team, "grantee": person, "verbs": ["MANAGE"]})
            }
            "add_grants" | "remove_grants" => {
                json!({"object": ws, "grantee": person, "verbs": ["USE"]})
            }
            "explain_access" => json!({"principal": person, "verb": "USE", "object": ws}),
            "set_org_role_binding" => json!({"roles": ["org_admin"]}),
            "set_role_binding" => json!({"roles": ["viewer"]}),
            "set_workspace_setting" => json!({"value": true}),
            "set_org_setting" => json!({"value": 60}),
            // Not the password: a change that worked would end the admin's other sessions.
            "change_my_password" => json!({
                "current": "not the password at all", "new": "another long enough password",
            }),
            "rename_my_credential" => json!({"name": "walked"}),
            "create_compute" => json!({"name": "mine", "size": "XS"}),
            "update_compute" => json!({"idle_timeout": 120}),
            "resize_compute" => json!({"size": "S"}),
            // The compute has no member here: waiting for the statement would spend the default 10 seconds on each
            // caller it takes, of the 60 the test has.
            "run_statement" => json!({"compute": "etl", "text": "SELECT 1", "wait_timeout": 0}),
            "patch_object" | "patch_catalog" | "patch_schema" => json!({"comment": "changed"}),
            "create_catalog" | "create_schema" => json!({"name": "walked"}),
            "rename_object" => json!({"name": "walked"}),
            "create_branch" => json!({"name": "walk", "scope": "workspace"}),
            "create_webhook" => json!({
                "name": "walk", "url": "https://hooks.example.com/walk", "events": ["compute.started"],
            }),
            "update_webhook" => json!({"name": "renamed"}),
            "create_tag" => json!({"key": "walked", "allowed_values": ["a"]}),
            "assign_tag" => json!({}),
            "update_tag" => json!({"description": "changed"}),
            "create_context_item" | "update_context_item" => json!({
                "name": "Churn", "source": "the data team", "published": true,
                "document": {"kind": "term", "definition": "Customers who left."},
            }),
            "create_agent" => json!({
                "name": "second", "owner": {"kind": "person", "id": person}, "purpose": "Walk",
            }),
            "update_agent" => json!({"purpose": "Changed"}),
            "transfer_agent" => {
                json!({"owner": {"kind": "person", "id": PersonId::from_uuid(self.admin).to_string()}})
            }
            "create_agent_credential" | "suspend_agent" => json!({}),
            "admit_agent" => json!({"agent": self.named["agent"]}),
            "create_job" => json!({
                "name": "walked",
                "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 1"]}]},
            }),
            "update_job" => json!({
                "definition": {"tasks": [{"key": "load", "kind": "sql", "statements": ["SELECT 2"]}]},
            }),
            "create_compute_policy" => json!({"subject": self.named["person"], "max_size": "S"}),
            "update_compute_policy" => json!({"max_size": "XS"}),
            "create_budget" => json!({
                "name": "walked", "scope": {"kind": "workspace"}, "unit": "core_hours", "amount": 100,
            }),
            "update_budget" => json!({"amount": 200}),
            "declare_cost_tags" => json!({"keys": [{"key": "team"}]}),
            "create_dashboard" => {
                json!({"name": "walk", "document": {"version": 1, "title": "Walk"}})
            }
            "update_dashboard" => json!({"document": {"version": 1, "title": "Walk"}}),
            "create_saved_query" => json!({
                "name": "walk", "document": {"version": 1, "title": "Walk", "sql": "SELECT 1"},
            }),
            "update_saved_query" => json!({
                "document": {"version": 1, "title": "Walk", "sql": "SELECT 1"},
            }),
            "restore_dashboard" | "restore_saved_query" => json!({"number": 1}),
            "run_dashboard" => json!({}),
            "create_alert" => alert("walked"),
            "update_alert" => json!({"enabled": false}),
            "create_alert_rule" => {
                json!({"name": "walked", "kind": "query_long", "params": {"seconds": 60}})
            }
            "update_alert_rule" => json!({"enabled": false}),
            "update_flag" => json!({"description": "changed"}),
            "set_flag_rule" => json!({"value": true}),
            "add_person" => json!({"name": "New", "email": "new@example.com"}),
            "create_oidc_provider" => json!({
                "name": "Other", "issuer": "https://other.example.com", "client_id": "krishiv",
                "client_secret_ref": "env:WALK",
            }),
            "update_oidc_provider" => json!({"name": "Renamed"}),
            "set_organization_quotas" => json!({"compute_vcpus": 64}),
            "add_member" | "add_team_member" => json!({"principal": self.named["other"]}),
            "create_my_token" | "create_service_token" => json!({"name": "second"}),
            "create_trust_rule" => trust_rule(),
            "plan_project_deployment" => json!({
                "bundle": format!("sha256:{}", "11".repeat(32)), "params": {}, "resources": [],
            }),
            "undrop_catalog" | "undrop_schema" | "undrop_object" | "deactivate_person" => json!({}),
            "create_service_principal"
            | "create_team"
            | "create_workspace"
            | "update_me"
            | "update_organization"
            | "update_person"
            | "update_service_principal"
            | "update_team"
            | "update_workspace" => json!({"name": "renamed"}),
            _ => Value::Null,
        }
    }
}

/// The body that makes an alert on the admin's saved query `orders`.
fn alert(name: &str) -> Value {
    let document = json!({
        "version": 1, "title": "Too few orders", "saved_query": "orders",
        "condition": {"type": "any_rows"}, "every_minutes": 60,
    });
    json!({"name": name, "document": document, "saved_query_version": 1})
}

#[tokio::test]
async fn every_operation_refuses_those_who_may_not_use_it() -> TestResult {
    let mut w = World::new().await?;
    let boss = w.session(w.admin).await?;
    let token = w.token(w.admin).await?;
    w.fill(&boss, token).await?;
    let member = w.member("member", None).await?;
    let member = w.session(member).await?;
    let viewer = w.member("viewer", Some("viewer")).await?;
    let viewer = w.session(viewer).await?;
    let outsider = w.person("outsider").await?;
    let outsider = w.session(outsider).await?;
    let operations = operations()?;
    let mut all: Vec<_> = operations.iter().map(|(id, e)| (*id, *e)).collect();
    // What removes things comes last, and what ends the caller's own session after everything else.
    all.sort_by_key(|(id, e)| {
        // A tag is taken off its object while both are there.
        let removes =
            (e.method.as_str() == "DELETE" && *id != "unassign_tag") || id.starts_with("purge");
        (*id == "revoke_my_sessions", removes, *id)
    });
    // These three change nothing but what is their own, so they walk at the same time. The admin, who changes and
    // removes what the calls name, comes after them.
    let (member, viewer, outsider) = tokio::try_join!(
        w.walk(&member, &all),
        w.walk(&viewer, &all),
        w.walk(&outsider, &all),
    )?;
    let boss = w.walk(&boss, &all).await?;
    let mut answers: BTreeMap<&str, Vec<(u16, Value)>> = BTreeMap::new();
    for walked in [member, viewer, outsider, boss] {
        for ((id, _), answer) in all.iter().zip(walked) {
            answers.entry(id).or_default().push(answer);
        }
    }
    w.stop().await?;

    let expected: BTreeMap<&str, [u16; 4]> = ANSWERS.iter().copied().collect();
    assert_eq!(
        expected.len(),
        ANSWERS.len(),
        "an operation is listed twice"
    );
    let mut wrong = Vec::new();
    for (id, got) in &answers {
        let statuses: Vec<u16> = got.iter().map(|(status, _)| *status).collect();
        match expected.get(id) {
            Some(want) if statuses == want => {}
            want => wrong.push(format!(
                "{id}: {statuses:?}, not {want:?}; the admin's answer: {}",
                got[3].1
            )),
        }
    }
    for id in expected.keys().filter(|id| !answers.contains_key(*id)) {
        wrong.push(format!("{id}: no such operation is served"));
    }
    for (id, nothing_for) in EMPTY {
        for (caller, (status, body)) in answers[id].iter().enumerate() {
            let nothing = body["items"].as_array().is_some_and(Vec::is_empty);
            let expects_nothing = nothing_for.contains(&caller);
            if *status == 200 && nothing != expects_nothing && (expects_nothing || caller == 3) {
                wrong.push(format!("{id}: caller {caller} reads {body}"));
            }
        }
    }
    // Who manages nothing reads their own grants of an object, not those of others.
    for (caller, (_, body)) in answers["list_grants"].iter().enumerate() {
        if body.to_string().contains("\"target\"") != (caller == 3) {
            wrong.push(format!("list_grants: caller {caller} reads {body}"));
        }
    }
    for (caller, (status, body)) in answers["get_usage"].iter().enumerate() {
        let scope = if caller == 3 { "workspace" } else { "own" };
        if *status == 200 && body["scope"] != scope {
            wrong.push(format!("get_usage: caller {caller} reads {body}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
