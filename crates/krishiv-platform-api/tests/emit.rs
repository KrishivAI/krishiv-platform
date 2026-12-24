// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The product event emitters through the frame, against a real database (FA-1 E1).

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use krishiv_platform_api::access::{AccessCheck, CheckFuture};
use krishiv_platform_api::analytics_switch::{ANALYTICS_EVENTS, AnalyticsSwitch};
use krishiv_platform_api::emit::{Events, PRODUCT_EVENTS};
use krishiv_platform_api::product_events::EventQueue;
use krishiv_platform_api::{
    ApiRouter, Audit, Caller, CallerClient, CallerService, CallerSession, Credential, FrameConfig,
    HttpError, Listener, Method, Metrics, RouteEntry, RouteTable,
};
use krishiv_platform_ext::{EventSink, EventWrite};
use krishiv_platform_http::route::READ_POINTS;
use krishiv_platform_testkit::TestDb;
use krishiv_platform_types::events::ProductEvent;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn Error>>;

const MANAGE: Credential = Credential::Needs {
    verb: "manage",
    resource_kind: "compute",
};

static SET: RouteEntry = RouteEntry::new(
    Method::Put,
    "/api/v1/w/{ws}/flags/{flag}",
    MANAGE,
    Audit::Action("flag.update"),
);
static REFUSE: RouteEntry = RouteEntry::new(
    Method::Delete,
    "/api/v1/w/{ws}/flags/{flag}",
    MANAGE,
    Audit::Action("flag.delete"),
);
static MISSING: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/flags",
    MANAGE,
    Audit::ReadNotRecorded,
);

struct Allow;

impl AccessCheck for Allow {
    fn check<'a>(
        &'a self,
        _caller: &'a Caller,
        _verb: &'static str,
        _resource_kind: &'static str,
        _entry: &'static RouteEntry,
        _params: &'a [(String, String)],
    ) -> CheckFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

#[derive(Default)]
struct Sink(Mutex<Vec<ProductEvent>>);

impl EventSink for Sink {
    fn write<'a>(&'a self, batch: &'a [ProductEvent]) -> EventWrite<'a> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend_from_slice(batch);
            Ok(())
        })
    }
}

#[derive(Clone, Copy)]
struct As {
    caller: Caller,
    client: CallerClient,
    session: Option<Uuid>,
    service: bool,
}

struct Fixture {
    db: TestDb,
    who: As,
    queue: Arc<EventQueue>,
}

async fn fixture(setting: Option<&str>) -> Result<Fixture, Box<dyn Error>> {
    let db = TestDb::new().await?;
    let org = Uuid::new_v4();
    let mut tx = db.store.organization(org).await?;
    sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
        .bind(org)
        .execute(&mut *tx)
        .await?;
    if let Some(value) = setting {
        sqlx::query("INSERT INTO org_settings (org_id, key, value) VALUES ($1, $2, $3)")
            .bind(org)
            .bind(ANALYTICS_EVENTS)
            .bind(value)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Fixture {
        db,
        who: As {
            caller: Caller {
                org_id: org,
                principal_id: Uuid::new_v4(),
            },
            client: CallerClient::Console,
            session: Some(Uuid::new_v4()),
            service: false,
        },
        queue: Arc::new(EventQueue::new(1000, Arc::new(Metrics::new()))),
    })
}

impl Fixture {
    fn app(&self, who: As, with_events: bool) -> Result<Router, Box<dyn Error>> {
        let table = RouteTable::new(vec![&SET, &REFUSE, &MISSING, &PRODUCT_EVENTS])
            .map_err(|p| format!("{p:?}"))?;
        let switch = AnalyticsSwitch::new(self.db.store.clone(), Duration::ZERO);
        let events = Arc::new(Events::new(switch, Arc::clone(&self.queue), [7; 32]));
        let sign_in = axum::middleware::from_fn(move |mut request: Request, next: Next| {
            let extensions = request.extensions_mut();
            extensions.insert(who.caller);
            extensions.insert(who.client);
            if let Some(session) = who.session {
                extensions.insert(CallerSession(session));
            }
            if who.service {
                extensions.insert(CallerService);
            }
            next.run(request)
        });
        Ok(ApiRouter::<()>::new(table, Listener::Public)
            .access(Arc::new(Allow))
            .authenticate(sign_in)
            .events(with_events.then_some(events))
            .mount(&SET, || async { StatusCode::NO_CONTENT })?
            .mount(&REFUSE, || async {
                HttpError(ApiError::new(ErrorCode::InvalidRequest, "no"))
            })?
            .mount(&MISSING, || async { StatusCode::NOT_FOUND })?
            .mount_product_events()?
            .finish((), FrameConfig::default())?)
    }

    /// What was queued since the last call.
    async fn queued(&self) -> Vec<ProductEvent> {
        let sink = Sink::default();
        self.queue.flush(&sink).await;
        sink.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> Result<StatusCode, Box<dyn Error>> {
    let request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))?;
    Ok(app.clone().oneshot(request).await?.status())
}

async fn beacon(app: &Router, events: Value) -> Result<StatusCode, Box<dyn Error>> {
    call(
        app,
        "POST",
        "/api/v1/me/product-events",
        Some(json!({ "events": events })),
    )
    .await
}

fn page_view() -> Value {
    json!({ "event": "console.page_view", "route": "/w/{ws}/dashboards" })
}

#[test]
fn a_batch_of_events_costs_the_points_of_a_read() {
    assert_eq!(PRODUCT_EVENTS.request_points, READ_POINTS);
}

#[tokio::test]
async fn the_console_sends_an_event_and_who_is_only_hashed() -> TestResult {
    let f = fixture(Some("\"on\"")).await?;
    let app = f.app(f.who, true)?;
    assert_eq!(
        beacon(&app, json!([page_view()])).await?,
        StatusCode::ACCEPTED
    );
    let events = f.queued().await;
    // The route that takes events is not itself an `api.request`.
    let [event] = events.as_slice() else {
        return Err(format!("one event, got {events:?}").into());
    };
    assert_eq!(event.event, "console.page_view");
    assert_eq!(event.route.as_deref(), Some("/w/{ws}/dashboards"));
    assert_eq!(event.org_id, f.who.caller.org_id.to_string());
    assert_eq!(event.workspace_id, None);
    let text = serde_json::to_string(event)?;
    assert!(text.contains("\"console\""), "{text}");
    assert_eq!(event.actor.len(), 64);
    assert!(
        !text.contains(&f.who.caller.principal_id.to_string()),
        "{text}"
    );
    let session = event.session.as_deref().unwrap_or_default();
    assert_eq!(session.len(), 64);
    assert_ne!(session, event.actor);
    Ok(())
}

#[tokio::test]
async fn a_batch_with_one_event_that_is_not_allowed_is_refused_whole() -> TestResult {
    let f = fixture(Some("\"on\"")).await?;
    let app = f.app(f.who, true)?;
    let bad = [
        json!({ "event": "nothing.declared", "route": "/w" }),
        json!({ "event": "api.request", "route": "/w" }),
        json!({ "event": "console.page_view", "route": "/w?q=1" }),
    ];
    for event in bad {
        let status = beacon(&app, json!([page_view(), event])).await?;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{event}");
    }
    let many = vec![page_view(); 101];
    assert_eq!(beacon(&app, json!(many)).await?, StatusCode::BAD_REQUEST);
    assert_eq!(f.queued().await.len(), 0);
    let most = vec![page_view(); 100];
    assert_eq!(beacon(&app, json!(most)).await?, StatusCode::ACCEPTED);
    assert_eq!(f.queued().await.len(), 100);
    Ok(())
}

#[tokio::test]
async fn nothing_is_kept_while_analytics_is_off_or_there_is_nowhere_to_keep_it() -> TestResult {
    for (setting, with_events) in [
        (None, true),
        (Some("\"off\""), true),
        (Some("\"on\""), false),
    ] {
        let f = fixture(setting).await?;
        let app = f.app(f.who, with_events)?;
        assert_eq!(
            beacon(&app, json!([page_view()])).await?,
            StatusCode::ACCEPTED
        );
        let flag = format!(
            "/api/v1/w/{}/flags/a",
            WorkspaceId::from_uuid(Uuid::new_v4())
        );
        assert_eq!(
            call(&app, "PUT", &flag, None).await?,
            StatusCode::NO_CONTENT
        );
        assert_eq!(f.queued().await.len(), 0, "{setting:?} {with_events}");
    }
    Ok(())
}

#[tokio::test]
async fn a_call_is_recorded_by_its_template_and_a_flag_write_also_as_a_change() -> TestResult {
    let f = fixture(Some("\"on\"")).await?;
    let app = f.app(f.who, true)?;
    let workspace = WorkspaceId::from_uuid(Uuid::new_v4());
    call(
        &app,
        "PUT",
        &format!("/api/v1/w/{workspace}/flags/secret"),
        None,
    )
    .await?;
    let events = f.queued().await;
    let names: Vec<&str> = events.iter().map(|e| e.event).collect();
    assert_eq!(names, ["flag.changed", "api.request"]);
    let call_event = &events[1];
    assert_eq!(
        call_event.route.as_deref(),
        Some("/api/v1/w/{ws}/flags/{flag}")
    );
    assert_eq!(call_event.status, Some(204));
    assert!(call_event.duration_ms.is_some());
    assert_eq!(call_event.workspace_id, Some(workspace.to_string()));
    assert_eq!(
        events[0].props.get("change").map(String::as_str),
        Some("updated")
    );
    let text = serde_json::to_string(&events)?;
    assert!(!text.contains("secret"), "the path is not kept: {text}");

    // A refused write changes nothing.
    call(
        &app,
        "DELETE",
        &format!("/api/v1/w/{workspace}/flags/a"),
        None,
    )
    .await?;
    let events = f.queued().await;
    assert_eq!(
        events.iter().map(|e| e.event).collect::<Vec<_>>(),
        ["api.request"]
    );
    assert_eq!(events[0].status, Some(400));

    // A `404` does not name the workspace.
    call(&app, "GET", &format!("/api/v1/w/{workspace}/flags"), None).await?;
    let events = f.queued().await;
    assert_eq!(events[0].status, Some(404));
    assert_eq!(events[0].workspace_id, None);
    Ok(())
}

#[tokio::test]
async fn the_kind_of_actor_follows_the_credential() -> TestResult {
    let f = fixture(Some("\"on\"")).await?;
    let token = As {
        client: CallerClient::Cli,
        session: None,
        ..f.who
    };
    let service = As {
        client: CallerClient::Api,
        session: None,
        service: true,
        ..f.who
    };
    let flag = format!(
        "/api/v1/w/{}/flags/a",
        WorkspaceId::from_uuid(Uuid::new_v4())
    );
    let mut seen = Vec::new();
    for who in [f.who, token, service] {
        call(&f.app(who, true)?, "PUT", &flag, None).await?;
        let events = f.queued().await;
        let event = serde_json::to_value(events.last().ok_or("no event")?)?;
        seen.push((event["source"].clone(), event["actor_kind"].clone()));
    }
    assert_eq!(
        seen,
        [
            (json!("console"), json!("person")),
            (json!("cli"), json!("token")),
            (json!("api"), json!("service")),
        ]
    );
    Ok(())
}
