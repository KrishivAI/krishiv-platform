// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The audit record of a refused call through the frame on a real Postgres: one for a refusal of the access check, of the token's limits, of the sign-in stage and
//! of the handler, committed before the answer.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use jiff::Timestamp;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::denials::Denials;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, CapScope, Credential, FrameConfig, HttpError, Listener, Method,
    Restricted, RouteEntry, RouteTable, TokenCap,
};
use krishiv_platform_testkit::{ManualClock, TestDb};
use krishiv_platform_types::{
    ApiError, ComputeId, ErrorCode, HiddenObject, OrgId, PersonId, PlatformId, TokenId, WorkspaceId,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "compute",
};

static CHANGE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/computes/{compute}",
    MANAGE,
    Audit::Action("compute.delete"),
);
static OWN: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/grants",
    MANAGE,
    Audit::Action("grant.delete"),
)
.records_own_denials();
static READ: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/computes",
    MANAGE,
    Audit::ReadNotRecorded,
);
static ORG: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/org",
    Credential::Needs {
        verb: "manage",
        resource_kind: "organization",
    },
    Audit::Action("organization.update"),
);
static MINE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/device-requests/{user_code}",
    Credential::Needs {
        verb: "use",
        resource_kind: "principal",
    },
    Audit::Action("token.device_deny"),
);
static TOKEN: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/me/tokens/{token}",
    Credential::Needs {
        verb: "use",
        resource_kind: "principal",
    },
    Audit::Action("token.delete"),
);
static SETTING: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/settings/{key}",
    MANAGE,
    Audit::Action("workspace_setting.set"),
);
static ENTRIES: [&RouteEntry; 7] = [&CHANGE, &OWN, &READ, &ORG, &MINE, &TOKEN, &SETTING];

/// The decision of every route: allow, or this error.
struct Decide(Option<ApiError>);

impl AccessCheck for Decide {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        let refused = self.0.clone();
        Box::pin(async move { refused.map_or(Ok(()), Err) })
    }
}

struct Fixture {
    db: TestDb,
    caller: Caller,
    workspace: Uuid,
    /// The compute `Etl`, as the API names it.
    etl: String,
}

async fn fixture() -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let caller = Caller {
        org_id: Uuid::new_v4(),
        principal_id: Uuid::new_v4(),
    };
    let workspace = Uuid::new_v4();
    let mut tx = db.store.organization(caller.org_id).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(caller.org_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'w')")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
         VALUES ($1, $2, 'w', 'w', 'w', 'local')",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let etl = Uuid::new_v4();
    let mut tx = db.store.workspace(caller.org_id, workspace).await?;
    sqlx::query(
        "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
         backend, spark_version, owner_principal, created_by, idle_timeout) \
         VALUES ($1, $2, $3, 'Etl', 'etl', 'caaaaaaaaaaaaaaaaaaaaaaaab', 'shared', 'small', 'sql', 'local', '4.1', \
         $4, $4, 1800)",
    )
    .bind(caller.org_id)
    .bind(workspace)
    .bind(etl)
    .bind(caller.principal_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Fixture {
        db,
        caller,
        workspace,
        etl: ComputeId::from_uuid(etl).to_string(),
    })
}

fn denied() -> ApiError {
    ApiError::permission_denied("You need MANAGE.", json!([{ "verb": "MANAGE" }]))
}

impl Fixture {
    /// The frame whose access check answers `decision` and whose handlers answer `handler`.
    fn app(
        &self,
        decision: Option<ApiError>,
        handler: Option<ApiError>,
    ) -> Result<ApiRouter<()>, Box<dyn Error>> {
        let table = RouteTable::new(ENTRIES.to_vec()).map_err(|p| format!("{p:?}"))?;
        let clock = Arc::new(ManualClock::at(
            "2026-12-13T10:00:30Z".parse::<Timestamp>()?,
        ));
        let mut router = ApiRouter::new(table, Listener::Public)
            .access(Arc::new(Decide(decision)))
            .denials(Denials::new(self.db.store.clone(), clock).settings(["run_code"]))
            .authenticate(Extension(self.caller));
        for entry in ENTRIES {
            let answer = handler.clone();
            router = router.mount(entry, move || async move {
                answer.map_or(Ok(StatusCode::NO_CONTENT), |e| Err(HttpError(e)))
            })?;
        }
        Ok(router)
    }

    fn built(
        &self,
        decision: Option<ApiError>,
        handler: Option<ApiError>,
    ) -> Result<Router, Box<dyn Error>> {
        Ok(self
            .app(decision, handler)?
            .finish((), FrameConfig::default())?)
    }

    fn compute(&self, name: &str) -> String {
        format!(
            "/api/v1/w/{}/computes/{name}",
            WorkspaceId::from_uuid(self.workspace)
        )
    }

    /// The records of both tables, the workspace's first.
    async fn records(&self) -> Result<Vec<Value>, Box<dyn Error>> {
        let mut admin = self.db.connect_admin().await?;
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT r::text FROM (\
             SELECT 1 AS n, at, jsonb_build_object('table', 'workspace', 'action', action, 'outcome', outcome, \
             'reason', reason_class, 'by', principal_id, 'object', object_kind || ' ' || object_id, \
             'privilege', privilege, 'chain', chain, 'support', support_id) AS r FROM audit_records \
             UNION ALL \
             SELECT 2, at, jsonb_build_object('table', 'organization', 'action', action, 'outcome', outcome, \
             'reason', reason_class, 'by', principal_id, 'object', object_kind || ' ' || object_id, \
             'privilege', privilege, 'chain', chain, 'support', support_id) FROM org_audit_records\
             ) all_records ORDER BY n, at",
        )
        .fetch_all(&mut admin)
        .await?;
        Ok(rows
            .iter()
            .map(|r| serde_json::from_str(r))
            .collect::<Result<_, _>>()?)
    }
}

async fn send(
    app: &Router,
    method: &str,
    uri: &str,
) -> Result<(StatusCode, Value), Box<dyn Error>> {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())?;
    let response = app.clone().oneshot(request).await?;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20).await?;
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)?
    };
    Ok((status, body))
}

#[tokio::test]
async fn a_refusal_of_the_check_and_one_of_the_handler_each_leave_one_record() -> TestResult {
    for (decision, handler) in [(Some(denied()), None), (None, Some(denied()))] {
        let f = fixture().await?;
        // Only the handler knows that the caller may see the compute of the name.
        let object = match handler {
            Some(_) => format!("compute {}", f.etl),
            None => format!("workspace {}", WorkspaceId::from_uuid(f.workspace)),
        };
        let app = f.built(decision, handler)?;
        let (status, body) = send(&app, "DELETE", &f.compute("etl")).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body["error"]["chain"], json!([{ "verb": "MANAGE" }]));
        assert_eq!(
            f.records().await?,
            vec![json!({
                "table": "workspace",
                "action": "compute.delete",
                "outcome": "denied",
                "reason": "permission_denied",
                "by": PersonId::from_uuid(f.caller.principal_id).to_string(),
                "object": object,
                "privilege": "MANAGE",
                "chain": [{ "verb": "MANAGE" }],
                "support": body["error"]["support_id"],
            })]
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_handler_that_records_its_own_refusals_is_recorded_for_the_checks_only() -> TestResult {
    let f = fixture().await?;
    let path = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(f.workspace));
    let app = f.built(None, Some(denied()))?;
    assert_eq!(send(&app, "DELETE", &path).await?.0, StatusCode::FORBIDDEN);
    assert_eq!(f.records().await?, Vec::<Value>::new());
    let app = f.built(Some(denied()), None)?;
    assert_eq!(send(&app, "DELETE", &path).await?.0, StatusCode::FORBIDDEN);
    let records = f.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0]["object"],
        format!("workspace {}", WorkspaceId::from_uuid(f.workspace))
    );
    Ok(())
}

#[tokio::test]
async fn a_missing_object_another_failure_a_plain_read_and_a_success_leave_none() -> TestResult {
    let f = fixture().await?;
    let path = f.compute("etl");
    for refused in [
        ApiError::not_found(),
        ApiError::new(ErrorCode::Conflict, "Not now."),
    ] {
        let app = f.built(Some(refused.clone()), None)?;
        send(&app, "DELETE", &path).await?;
        let app = f.built(None, Some(refused))?;
        send(&app, "DELETE", &path).await?;
    }
    let app = f.built(None, None)?;
    assert_eq!(send(&app, "DELETE", &path).await?.0, StatusCode::NO_CONTENT);
    let list = format!("/api/v1/w/{}/computes", WorkspaceId::from_uuid(f.workspace));
    let app = f.built(Some(denied()), None)?;
    assert_eq!(send(&app, "GET", &list).await?.0, StatusCode::FORBIDDEN);
    assert_eq!(f.records().await?, Vec::<Value>::new());
    Ok(())
}

#[tokio::test]
async fn equal_refusals_past_the_cap_are_counted_not_written() -> TestResult {
    let f = fixture().await?;
    let app = f.built(Some(denied()), None)?;
    for _ in 0..12 {
        let (status, _) = send(&app, "DELETE", &f.compute("etl")).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    assert_eq!(f.records().await?.len(), 10);
    let mut admin = f.db.connect_admin().await?;
    let counted: (i64, i64) = sqlx::query_as(
        "SELECT count, rows_written FROM audit_denial_counts WHERE key_level = 'identical'",
    )
    .fetch_one(&mut admin)
    .await?;
    assert_eq!(counted, (12, 10));
    Ok(())
}

#[tokio::test]
async fn a_route_of_the_organization_or_the_caller_is_recorded_in_the_organizations_table()
-> TestResult {
    let f = fixture().await?;
    let app = f.built(Some(denied()), None)?;
    assert_eq!(
        send(&app, "PATCH", "/api/v1/org").await?.0,
        StatusCode::FORBIDDEN
    );
    let secret = "/api/v1/me/device-requests/WDJB-MJHT";
    assert_eq!(send(&app, "DELETE", secret).await?.0, StatusCode::FORBIDDEN);
    let records = f.records().await?;
    let objects: Vec<_> = records
        .iter()
        .map(|r| (&r["table"], &r["object"]))
        .collect();
    let org = json!(format!(
        "organization {}",
        OrgId::from_uuid(f.caller.org_id)
    ));
    // The code in the path is a secret: the record names the caller instead.
    let caller = json!(format!(
        "principal {}",
        PersonId::from_uuid(f.caller.principal_id)
    ));
    let table = json!("organization");
    assert_eq!(objects, vec![(&table, &org), (&table, &caller)]);
    Ok(())
}

#[tokio::test]
async fn a_tokens_limit_is_recorded_and_does_not_tell_a_missing_workspace_from_one_it_may_not_use()
-> TestResult {
    let f = fixture().await?;
    let cap = TokenCap {
        scope: CapScope::Write,
        workspaces: Arc::from([Uuid::new_v4()]),
    };
    let app = f.built(None, None)?.layer(Extension(cap));
    let absent = format!(
        "/api/v1/w/{}/computes/etl",
        WorkspaceId::from_uuid(Uuid::new_v4())
    );
    for path in [f.compute("etl"), absent] {
        let (status, body) = send(&app, "DELETE", &path).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }
    let records = f.records().await?;
    let seen: Vec<_> = records
        .iter()
        .map(|r| (&r["table"], &r["reason"]))
        .collect();
    let reason = json!(krishiv_platform_api::TOKEN_SCOPE);
    assert_eq!(
        seen,
        vec![
            (&json!("workspace"), &reason),
            (&json!("organization"), &reason)
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_session_without_its_second_step_is_recorded() -> TestResult {
    let f = fixture().await?;
    let app = f.built(None, None)?.layer(Extension(Restricted));
    let (status, _) = send(&app, "DELETE", &f.compute("etl")).await?;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let records = f.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0]["reason"],
        krishiv_platform_api::SECOND_FACTOR_REQUIRED
    );
    assert_eq!(
        records[0]["object"],
        format!("workspace {}", WorkspaceId::from_uuid(f.workspace))
    );
    Ok(())
}

#[tokio::test]
async fn a_refusal_that_cannot_be_recorded_is_unavailable() -> TestResult {
    let f = fixture().await?;
    let app = f.built(Some(denied()), None)?;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("ALTER TABLE audit_denial_counts RENAME TO away")
        .execute(&mut admin)
        .await?;
    let (status, body) = send(&app, "DELETE", &f.compute("etl")).await?;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "unavailable");
    assert_eq!(body["error"]["chain"], Value::Null);
    Ok(())
}

/// The answer without its support id, which is the request's own.
fn unsigned((status, mut body): (StatusCode, Value)) -> (StatusCode, Value) {
    body["error"]["support_id"] = Value::Null;
    (status, body)
}

#[tokio::test]
async fn a_hidden_object_is_recorded_and_answers_as_a_missing_one() -> TestResult {
    let f = fixture().await?;
    let path = f.compute("etl");
    let of = |refused: ApiError| [(Some(refused.clone()), None), (None, Some(refused))];
    let mut missing = Vec::new();
    for (decision, handler) in of(ApiError::not_found()) {
        let app = f.built(decision, handler)?;
        missing.push(unsigned(send(&app, "DELETE", &path).await?));
    }
    assert_eq!(f.records().await?, Vec::<Value>::new());
    let mut hidden = Vec::new();
    for (decision, handler) in of(ApiError::hidden()) {
        let app = f.built(decision, handler)?;
        hidden.push(unsigned(send(&app, "DELETE", &path).await?));
    }
    assert_eq!(hidden, missing);
    assert_eq!(hidden[0].0, StatusCode::NOT_FOUND);
    // A checker that cannot tell marks a workspace that is not there: still nothing to record.
    let absent = format!(
        "/api/v1/w/{}/computes/etl",
        WorkspaceId::from_uuid(Uuid::new_v4())
    );
    let app = f.built(Some(ApiError::hidden()), None)?;
    assert_eq!(unsigned(send(&app, "DELETE", &absent).await?), hidden[0]);
    let records = f.records().await?;
    assert_eq!(records.len(), 2, "{records:?}");
    for r in &records {
        assert_eq!(r["outcome"], "denied");
        assert_eq!(r["reason"], "hidden_object");
        assert_eq!(
            r["object"],
            format!("workspace {}", WorkspaceId::from_uuid(f.workspace))
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_hidden_object_of_the_body_is_recorded_for_an_entry_with_its_own_records() -> TestResult {
    let f = fixture().await?;
    let path = format!("/api/v1/w/{}/grants", WorkspaceId::from_uuid(f.workspace));
    let hidden = |id: String| {
        ApiError::hidden_object(HiddenObject {
            kind: "compute",
            id: Some(id),
            privilege: "RUN",
        })
    };
    let app = f.built(None, Some(hidden(f.etl.clone())))?;
    assert_eq!(send(&app, "DELETE", &path).await?.0, StatusCode::NOT_FOUND);
    // Deleted since the handler found it: nothing is there to refuse.
    let gone = ComputeId::from_uuid(Uuid::new_v4()).to_string();
    let app = f.built(None, Some(hidden(gone)))?;
    assert_eq!(send(&app, "DELETE", &path).await?.0, StatusCode::NOT_FOUND);
    let records = f.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["object"], format!("compute {}", f.etl));
    assert_eq!(records[0]["privilege"], "RUN");
    assert_eq!(records[0]["reason"], "hidden_object");
    Ok(())
}

/// The gate looks up no name, and a `404` for a name is the same refusal whether an object has it: the records and the
/// counts of a name that is taken and of one that is not are equal.
#[tokio::test]
async fn a_name_that_is_taken_leaves_the_record_of_one_that_is_not() -> TestResult {
    let unseen = || ApiError::unseen_name("compute", "RUN");
    let cap = || TokenCap {
        scope: CapScope::Read,
        workspaces: Arc::from([]),
    };
    let calls: [(Option<ApiError>, Option<ApiError>, bool, Value); 3] = [
        (Some(denied()), None, false, json!("workspace")),
        (None, None, true, json!("workspace")),
        (None, Some(unseen()), false, json!("compute")),
    ];
    for (decision, handler, capped, kind) in calls {
        let f = fixture().await?;
        let mut app = f.built(decision, handler)?;
        if capped {
            app = app.layer(Extension(cap()));
        }
        let mut answers = Vec::new();
        for name in ["etl", "absent"] {
            answers.push(unsigned(send(&app, "DELETE", &f.compute(name)).await?));
        }
        assert_eq!(answers[0], answers[1]);
        let mut admin = f.db.connect_admin().await?;
        let records: Vec<String> = sqlx::query_scalar(
            "SELECT (to_jsonb(r) - 'id' - 'at' - 'support_id' - 'insert_order')::text FROM audit_records r ORDER BY at, id",
        )
        .fetch_all(&mut admin)
        .await?;
        assert_eq!(records.len(), 2, "{records:?}");
        assert_eq!(records[0], records[1]);
        let record: Value = serde_json::from_str(&records[0])?;
        assert_eq!(record["object_kind"], kind);
        assert_eq!(record["object_id"].is_null(), kind == "compute", "{record}");
        assert_eq!(record["compute_id"], Value::Null);
        let counts: Vec<i64> = sqlx::query_scalar(
            "SELECT count FROM audit_denial_counts WHERE key_level = 'identical'",
        )
        .fetch_all(&mut admin)
        .await?;
        assert_eq!(counts, [2]);
    }
    Ok(())
}

#[tokio::test]
async fn every_spelling_of_a_computes_name_is_one_object() -> TestResult {
    let f = fixture().await?;
    let app = f.built(None, Some(denied()))?;
    for name in ["etl", "ETL", "Etl"] {
        let (status, _) = send(&app, "DELETE", &f.compute(name)).await?;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let mut admin = f.db.connect_admin().await?;
    let objects: Vec<(Option<String>, Option<String>, Option<String>)> =
        sqlx::query_as("SELECT DISTINCT object_id, object_name, compute_id FROM audit_records")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(
        objects,
        vec![(
            Some(f.etl.clone()),
            Some("Etl".to_owned()),
            Some(f.etl.clone())
        )]
    );
    let keys: Vec<i64> =
        sqlx::query_scalar("SELECT count FROM audit_denial_counts WHERE key_level = 'identical'")
            .fetch_all(&mut admin)
            .await?;
    assert_eq!(keys, vec![3]);
    Ok(())
}

#[tokio::test]
async fn text_that_is_no_id_never_reaches_a_record() -> TestResult {
    let f = fixture().await?;
    let app = f.built(Some(denied()), None)?;
    let ws = WorkspaceId::from_uuid(f.workspace);
    let token = TokenId::from_uuid(Uuid::new_v4());
    let calls = [
        ("DELETE", "/api/v1/me/tokens/kpt_hunter2secret".to_owned()),
        ("DELETE", "/api/v1/me/tokens/%00".to_owned()),
        ("DELETE", format!("/api/v1/me/tokens/{token}")),
        ("DELETE", f.compute("hunter2secret")),
        ("DELETE", f.compute("%00")),
        ("PUT", format!("/api/v1/w/{ws}/settings/hunter2secret")),
        ("PUT", format!("/api/v1/w/{ws}/settings/run_code")),
    ];
    for (method, path) in &calls {
        let (status, body) = send(&app, method, path).await?;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    let caller = format!("principal {}", PersonId::from_uuid(f.caller.principal_id));
    let workspace = format!("workspace {ws}");
    let records = f.records().await?;
    let objects: Vec<_> = records
        .iter()
        .filter_map(|r| r["object"].as_str())
        .collect();
    assert_eq!(
        objects,
        [
            workspace.as_str(),
            &workspace,
            &workspace,
            "workspace_setting run_code",
            &caller,
            &caller,
            &format!("token {token}"),
        ]
    );
    Ok(())
}

#[tokio::test]
async fn a_record_that_cannot_be_written_does_not_tell_hidden_from_missing() -> TestResult {
    let f = fixture().await?;
    let mut admin = f.db.connect_admin().await?;
    sqlx::query("ALTER TABLE audit_denial_counts RENAME TO away")
        .execute(&mut admin)
        .await?;
    let mut answers = Vec::new();
    for refused in [ApiError::hidden(), ApiError::not_found()] {
        let app = f.built(None, Some(refused))?;
        answers.push(unsigned(send(&app, "DELETE", &f.compute("etl")).await?));
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0].0, StatusCode::SERVICE_UNAVAILABLE);
    Ok(())
}
