// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`tenancy_suite`] and [`plugin_suite`]: what every edition's [`Extensions`] must keep, checked against a real database
//! (feature `ext-suite`, for tests).
//!
//! Each installs the organization as `platformd init` and the setup page do, adds a second workspace and a person who
//! is a member of the first only, and drives the public router of [`start_with`](crate::serve::start_with).

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use krishiv_platform_api::denials::OBJECT_PARAMS;
use krishiv_platform_api::{AUDIT_ACTION_LIST, RouteEntry};
use krishiv_platform_http::{Audit, Credential};
use krishiv_platform_identity::setup::{SetupRequest, redeem};
use krishiv_platform_identity::token::{self, Expiry, NewRow};
use krishiv_platform_identity::{TokenKind, TokenScope};
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::{Housekeeping, Work};
use krishiv_platform_types::clock::{Clock, SystemClock};
use krishiv_platform_types::{PlatformId as _, WorkspaceId};
use tower::ServiceExt as _;
use uuid::Uuid;

use super::Extensions;
use crate::init::{self, InitArgs, LinkOutput};
use crate::serve::{ServeConfig, Started, public_entries_with, start_with};

/// The largest answer the suite reads.
const ANSWER_BYTES: usize = 1 << 20;

/// What the suite checked and what it found instead.
#[derive(Debug, thiserror::Error)]
pub enum SuiteError {
    /// An assertion of the suite.
    #[error("extensions suite: {0}")]
    Failed(String),
    /// A step of the suite could not run.
    #[error("extensions suite: {step}: {source}")]
    Step {
        /// What was being done.
        step: &'static str,
        /// Why it could not.
        source: Box<dyn std::error::Error + Send + Sync>,
    },
}

fn step<E>(step: &'static str) -> impl FnOnce(E) -> SuiteError
where
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    move |source| SuiteError::Step {
        step,
        source: source.into(),
    }
}

/// Checks `extensions` over `config`, whose database is migrated and has no organization yet:
///
/// 1. every entry of [`Tenancy::entries`](super::Tenancy::entries) is on the public listener, and the route table
///    assembles;
/// 2. a member of one workspace gets `404` on every `/api/v1/w/{ws}` route of another;
/// 3. after the mount and one pass of the work, the workspace `platformd init` made is `active` and serves its home
///    page;
/// 4. the work items have unique names, also beside the platform's own.
///
/// # Errors
/// [`SuiteError`] at the first check that fails.
pub async fn tenancy_suite(
    config: &ServeConfig,
    extensions: impl Fn() -> Extensions,
) -> Result<(), SuiteError> {
    let ext = extensions();
    entries_are_public(&ext)?;
    let started = start_with(config, &ext).await.map_err(step("the start"))?;
    let store = started.store.clone();
    let router = started.public_router.clone();
    let installed = install(&store).await?;
    let other = second_workspace(&store, installed.org).await?;
    let member = member_of(&store, installed.org, installed.workspace).await?;

    run_work(&store, ext.tenancy.work(&store)).await?;

    let get = async |ws: Uuid, token: &str| {
        let uri = format!("/api/v1/w/{}/home", WorkspaceId::from_uuid(ws));
        send(&router, Method::GET, &uri, token).await
    };
    for (who, token) in [("the admin", &installed.admin), ("a member", &member)] {
        let (status, body) = get(installed.workspace, token).await?;
        if status != StatusCode::OK {
            return Err(SuiteError::Failed(format!(
                "the home page of `init`'s workspace answered {who} {status}: {body}"
            )));
        }
    }
    isolated(&router, &ext, other, &member).await?;
    active(&store, installed.org, installed.workspace).await?;
    serves(started).await
}

/// The path parameters that name no object in a record: a code is a secret, and a path is the caller's text.
const UNNAMED_PARAMS: [&str; 2] = ["code", "path"];

/// Checks the plug-ins of `extensions` over `config`, whose database is migrated with them
/// ([`run_with`](crate::migrate::run_with)) and has no organization yet:
///
/// 1. they can be linked together ([`Extensions::check`]); every entry of theirs is on the public listener, and the
///    route table assembles;
/// 2. an action names the operation of each entry that records it, and each path parameter of such an entry has an
///    object's kind;
/// 3. the process starts, which refuses a table without its tenancy policies, and one pass of all the extensions'
///    work succeeds, with unique names, also beside the platform's own;
/// 4. a member of one workspace gets `404` on every `/api/v1/w/{ws}` route of another;
/// 5. the list of audit actions has theirs.
///
/// A plug-in's own test adds what its routes answer.
///
/// # Errors
/// [`SuiteError`] at the first check that fails.
pub async fn plugin_suite(
    config: &ServeConfig,
    extensions: impl Fn() -> Extensions,
) -> Result<(), SuiteError> {
    let ext = extensions();
    ext.check().map_err(step("the declarations"))?;
    entries_are_public(&ext)?;
    records_are_declared(&ext)?;
    let started = start_with(config, &ext).await.map_err(step("the start"))?;
    let store = started.store.clone();
    let router = started.public_router.clone();
    let installed = install(&store).await?;
    let other = second_workspace(&store, installed.org).await?;
    let member = member_of(&store, installed.org, installed.workspace).await?;
    let mut work = ext.tenancy.work(&store);
    work.extend(ext.plugin_work(&store));
    run_work(&store, work).await?;
    isolated(&router, &ext, other, &member).await?;
    let list = AUDIT_ACTION_LIST.path;
    let (status, body) = send(&router, Method::GET, list, &installed.admin).await?;
    for entry in ext.plugin_actions() {
        if status != StatusCode::OK || !body.contains(&format!("\"{}\"", entry.action)) {
            return Err(SuiteError::Failed(format!(
                "{list} answered {status} without the action `{}`",
                entry.action
            )));
        }
    }
    serves(started).await
}

/// The process registers its whole work, the platform's and the extensions', then serves and stops.
async fn serves(started: Started) -> Result<(), SuiteError> {
    let run = started.run(std::future::ready(()));
    run.await.map_err(step("the run of the process"))
}

fn records_are_declared(ext: &Extensions) -> Result<(), SuiteError> {
    let actions = ext.plugin_actions();
    let own = ext.plugin_params();
    let known = |entry: &RouteEntry, param: &str| {
        let mut platform = OBJECT_PARAMS.iter().copied().flatten();
        platform.any(|(name, _)| *name == param)
            || own
                .iter()
                .any(|(of, name, _)| std::ptr::eq(*of, entry) && *name == param)
            || UNNAMED_PARAMS.contains(&param)
    };
    for entry in ext.plugin_entries() {
        let (Audit::Action(action) | Audit::AuditedRead(action)) = entry.makes() else {
            continue;
        };
        let operation = entry.doc.map(|doc| doc.operation_id);
        let named = actions.iter().any(|a| {
            a.action == action
                && operation.is_none_or(|operation| a.operations.contains(&operation))
        });
        if !named {
            return Err(SuiteError::Failed(format!(
                "the action `{action}` does not name the operation {operation:?}"
            )));
        }
        let params = entry.path.split('{').skip(1);
        if let Some(param) = params
            .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
            .find(|name| !known(entry, name))
        {
            return Err(SuiteError::Failed(format!(
                "the parameter `{param}` of {} {} has no object's kind",
                entry.method, entry.path
            )));
        }
    }
    Ok(())
}

fn entries_are_public(ext: &Extensions) -> Result<(), SuiteError> {
    let public = public_entries_with(ext);
    for entry in ext
        .tenancy
        .entries()
        .into_iter()
        .chain(ext.plugin_entries())
    {
        if !public.iter().any(|e| std::ptr::eq(*e, entry)) {
            return Err(SuiteError::Failed(format!(
                "{} {} is not on the public listener",
                entry.method, entry.path
            )));
        }
    }
    crate::route_table_with(ext)
        .map(drop)
        .map_err(|problems| SuiteError::Failed(format!("the route table: {problems:?}")))
}

struct Installed {
    org: Uuid,
    workspace: Uuid,
    admin: String,
}

/// `platformd init`, then the setup page: the organization, its admin and the `default` workspace.
async fn install(store: &Store) -> Result<Installed, SuiteError> {
    let args = InitArgs {
        recover: false,
        output: LinkOutput::Plain,
        region: None,
        cell: None,
        secrets: Vec::new(),
        replace: krishiv_platform_store::program_secret::Replace::Never,
    };
    let (identity, _, link, _) = init::write(store, &args).await.map_err(step("init"))?;
    let link = link.ok_or_else(|| SuiteError::Failed("init made no setup link".to_owned()))?;
    let password = format!("suite-{}", Uuid::new_v4());
    let redeemed = redeem(
        store,
        &SetupRequest {
            code: &link.secret,
            organization: Some("Suite"),
            name: "Admin",
            email: "admin@suite.invalid",
            password: &password,
        },
    )
    .await
    .map_err(step("the setup of the organization"))?;
    let org = identity.org_id;
    let workspace = redeemed
        .workspace_id
        .ok_or_else(|| SuiteError::Failed("the setup made no `default` workspace".to_owned()))?;
    let person = redeemed.principal_id;
    redeemed
        .tx
        .commit()
        .await
        .map_err(step("the setup of the organization"))?;
    let mut tx = store
        .organization(org)
        .await
        .map_err(step("the admin's token"))?;
    let admin = personal_token(&mut tx, org, person).await?;
    tx.commit().await.map_err(step("the admin's token"))?;
    Ok(Installed {
        org,
        workspace,
        admin,
    })
}

async fn personal_token(
    conn: &mut sqlx::PgConnection,
    org: Uuid,
    principal: Uuid,
) -> Result<String, SuiteError> {
    let made = token::create(
        conn,
        org,
        &NewRow {
            kind: TokenKind::Personal,
            principal_id: principal,
            name: "tenancy-suite",
            scope: TokenScope::Write,
            expiry: Expiry::Longest,
            workspaces: &[],
        },
    )
    .await
    .map_err(step("a token"))?
    .map_err(|refused| SuiteError::Failed(format!("a token is refused: {refused:?}")))?;
    Ok(made.text.expose().to_owned())
}

/// A second workspace, inserted by hand: the open platform has no route that makes one.
async fn second_workspace(store: &Store, org: Uuid) -> Result<Uuid, SuiteError> {
    const STEP: &str = "the second workspace";
    let ws = Uuid::new_v4();
    let label = format!("s{}", ws.simple());
    let mut tx = store.workspace(org, ws).await.map_err(step(STEP))?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', $1)")
        .bind(&label)
        .execute(&mut *tx)
        .await
        .map_err(step(STEP))?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'other', 'other', $3, 'local')",
    )
    .bind(org)
    .bind(ws)
    .bind(&label)
    .execute(&mut *tx)
    .await
    .map_err(step(STEP))?;
    tx.commit().await.map_err(step(STEP))?;
    Ok(ws)
}

/// A person who is a member of `workspace` and of nothing else, and their token.
async fn member_of(store: &Store, org: Uuid, workspace: Uuid) -> Result<String, SuiteError> {
    const STEP: &str = "the member";
    let person = Uuid::new_v4();
    let mut tx = store.workspace(org, workspace).await.map_err(step(STEP))?;
    sqlx::query(
        "INSERT INTO principals (org_id, id, kind, name, name_key, email, email_key) \
         VALUES ($1, $2, 'person', 'Member', 'member', 'member@suite.invalid', 'member@suite.invalid')",
    )
    .bind(org)
    .bind(person)
    .execute(&mut *tx)
    .await
    .map_err(step(STEP))?;
    sqlx::query(
        "INSERT INTO workspace_members (org_id, workspace_id, principal_id, added_by) VALUES ($1, $2, $3, $3)",
    )
    .bind(org)
    .bind(workspace)
    .bind(person)
    .execute(&mut *tx)
    .await
    .map_err(step(STEP))?;
    let token = personal_token(&mut tx, org, person).await?;
    tx.commit().await.map_err(step(STEP))?;
    Ok(token)
}

/// One pass of `work`, its names unique.
async fn run_work(store: &Store, work: Vec<Arc<dyn Work>>) -> Result<(), SuiteError> {
    const STEP: &str = "the work";
    let mut names = BTreeSet::new();
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let mut loop_ = Housekeeping::new(store.clone(), clock, Uuid::new_v4());
    for piece in work {
        if !names.insert(piece.name()) {
            return Err(SuiteError::Failed(format!(
                "two work items are named `{}`",
                piece.name()
            )));
        }
        loop_.register(piece).map_err(step(STEP))?;
    }
    loop_.start().await.map_err(step(STEP))?;
    let report = loop_.pass().await.map_err(step(STEP))?;
    if report.failed.is_empty() && report.lost.is_empty() {
        Ok(())
    } else {
        Err(SuiteError::Failed(format!("the work's pass: {report:?}")))
    }
}

async fn send(
    router: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
) -> Result<(StatusCode, String), SuiteError> {
    const STEP: &str = "a request";
    let peer = SocketAddr::from(([127, 0, 0, 1], 40_000));
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header("Idempotency-Key", Uuid::new_v4().to_string())
        .header(header::CONTENT_TYPE, "application/json")
        .extension(ConnectInfo(peer))
        .body(Body::from("{}"))
        .map_err(step(STEP))?;
    let response = router.clone().oneshot(request).await.map_err(step(STEP))?;
    let status = response.status();
    let body = to_bytes(response.into_body(), ANSWER_BYTES)
        .await
        .map_err(step(STEP))?;
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// Every `/api/v1/w/{ws}` route of `other` answers the member `404`; other path parameters get a fresh id. A route
/// that reads its own token (`Credential::Public`: a compute's report) answers `401`, as to any other token.
async fn isolated(
    router: &axum::Router,
    ext: &Extensions,
    other: Uuid,
    member: &str,
) -> Result<(), SuiteError> {
    let mut wrong = Vec::new();
    for entry in public_entries_with(ext) {
        if !entry.path.starts_with("/api/v1/w/{ws}") {
            continue;
        }
        let uri = entry
            .path
            .split('/')
            .map(|part| match part {
                "{ws}" => WorkspaceId::from_uuid(other).to_string(),
                // A custom verb stays with its id: `{op}:cancel`.
                p => match p.strip_prefix('{').and_then(|rest| rest.split_once('}')) {
                    Some((_, verb)) => format!("{}{verb}", Uuid::new_v4()),
                    None => p.to_owned(),
                },
            })
            .collect::<Vec<_>>()
            .join("/");
        let method = Method::from_bytes(entry.method.to_string().as_bytes())
            .map_err(step("an entry's method"))?;
        let (status, _) = send(router, method, &uri, member).await?;
        let expected = if entry.credential == Credential::Public {
            StatusCode::UNAUTHORIZED
        } else {
            StatusCode::NOT_FOUND
        };
        if status != expected {
            wrong.push(format!(
                "{} {} {status}, not {expected}",
                entry.method, entry.path
            ));
        }
    }
    if wrong.is_empty() {
        Ok(())
    } else {
        Err(SuiteError::Failed(format!(
            "a member of another workspace is not refused by: {}",
            wrong.join(", ")
        )))
    }
}

async fn active(store: &Store, org: Uuid, workspace: Uuid) -> Result<(), SuiteError> {
    const STEP: &str = "`init`'s workspace";
    let mut tx = store.workspace(org, workspace).await.map_err(step(STEP))?;
    let state: String = sqlx::query_scalar("SELECT state FROM workspaces WHERE id = $1")
        .bind(workspace)
        .fetch_one(&mut *tx)
        .await
        .map_err(step(STEP))?;
    tx.rollback().await.map_err(step(STEP))?;
    if state == "active" {
        Ok(())
    } else {
        Err(SuiteError::Failed(format!(
            "the workspace `init` made is {state}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ext::Plugin;
    use krishiv_platform_api::Method as Verb;
    use krishiv_platform_types::{AuditAction, AuditRecords};

    const SET: AuditAction = AuditAction {
        action: "page.set",
        operations: &[],
        audited_read: false,
        changes: &[],
        records: AuditRecords::One,
    };

    const fn entry(path: &'static str) -> RouteEntry {
        let credential = Credential::Needs {
            verb: "use",
            resource_kind: "workspace",
        };
        RouteEntry::new(Verb::Put, path, credential, Audit::Action(SET.action))
    }

    static ONE: RouteEntry = entry("/api/v1/w/{ws}/test-ones/{page}");
    static TWO: RouteEntry = entry("/api/v1/w/{ws}/test-twos/{page}");

    struct Pages {
        name: &'static str,
        entry: &'static RouteEntry,
        params: &'static [(&'static str, &'static str)],
    }

    impl Plugin for Pages {
        fn name(&self) -> &'static str {
            self.name
        }
        fn entries(&self) -> Vec<&'static RouteEntry> {
            vec![self.entry]
        }
        fn audit_actions(&self) -> &'static [AuditAction] {
            &[SET]
        }
        fn object_params(&self) -> &'static [(&'static str, &'static str)] {
            self.params
        }
    }

    #[test]
    fn a_parameter_that_only_another_plugin_declares_is_found() {
        const PAGE: &[(&str, &str)] = &[("page", "page")];
        let check = |second| {
            let one = Pages {
                name: "one",
                entry: &ONE,
                params: PAGE,
            };
            let two = Pages {
                name: "two",
                entry: &TWO,
                params: second,
            };
            records_are_declared(&Extensions {
                plugins: vec![Arc::new(one), Arc::new(two)],
                ..Extensions::open()
            })
        };
        assert!(check(PAGE).is_ok());
        let found = check(&[]).err().map(|e| e.to_string()).unwrap_or_default();
        assert!(
            found.contains("`page`") && found.contains("test-twos"),
            "{found}"
        );
    }
}
