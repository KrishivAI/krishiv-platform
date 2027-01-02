// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(clippy::unwrap_used, reason = "test code")]

use std::sync::atomic::{AtomicUsize, Ordering};

use krishiv_platform_api::sandboxes::{
    ComputeRoute, SandboxKey, SandboxState, SourceHost, TaskAttempt,
};
use krishiv_platform_sandbox_backend::{Profile, SandboxSize};
use krishiv_platform_types::{ComputeId, JobId, OrgId, PlatformId, RunId, SandboxId, WorkspaceId};
use uuid::Uuid;

use super::super::*;

const NOW: Timestamp = Timestamp::UNIX_EPOCH;

/// Answers as told, and counts the tokens.
#[derive(Debug)]
struct Fake {
    owner: Result<(), IdentityError>,
    life: SignedDuration,
    tokens: AtomicUsize,
}

impl Owners for Fake {
    fn may_run<'a>(&'a self, _: &'a Row, _: &'a RequestedBy) -> SeamFuture<'a, (), IdentityError> {
        Box::pin(async { self.owner.clone() })
    }
}

impl Tokens for Fake {
    fn workspace_token<'a>(
        &'a self,
        sandbox: &'a Row,
        by: &'a RequestedBy,
        now: Timestamp,
    ) -> SeamFuture<'a, WorkspaceToken, IdentityError> {
        Box::pin(async move {
            self.tokens.fetch_add(1, Ordering::Relaxed);
            Ok(WorkspaceToken {
                text: Sensitive::new(format!("{}: {by:?}", sandbox.owner)),
                expires_at: now + self.life,
            })
        })
    }
}

fn fake(owner: Result<(), IdentityError>, minutes: i64) -> Arc<Fake> {
    Arc::new(Fake {
        owner,
        life: SignedDuration::from_mins(minutes),
        tokens: AtomicUsize::new(0),
    })
}

fn service(kind: ServiceKind, name: &str, host: &str, scheme: &'static str) -> Service {
    let at = InCellEndpoint {
        name: name.to_owned(),
        host: host.to_owned(),
        port: 8443,
    };
    Service {
        kind,
        at,
        scheme,
        rest: "",
    }
}

fn maker(fake: &Arc<Fake>) -> IdentityMaker {
    let config = IdentityConfig {
        services: vec![
            service(ServiceKind::Connect, "router", "127.0.0.1", "sc"),
            service(ServiceKind::Gateway, "gateway", "::1", "https"),
        ],
        git_services: Vec::new(),
        trust: "the roots".into(),
        without_hosts_file: vec!["local-process".to_owned()],
    };
    IdentityMaker::new(fake.clone(), fake.clone(), config)
}

fn row(by: &RequestedBy, backend: &str) -> Row {
    let without_compute = matches!(
        by,
        RequestedBy::GitOperation { .. } | RequestedBy::Ingest { .. }
    );
    Row {
        key: SandboxKey {
            org: OrgId::from_uuid(Uuid::from_u128(1)),
            workspace: WorkspaceId::from_uuid(Uuid::from_u128(2)),
            id: SandboxId::from_uuid(Uuid::from_u128(3)),
        },
        profile: Profile::Task,
        owner: Uuid::from_u128(4),
        requested_by: crate::row::requested_by(by),
        compute: (!without_compute).then(|| ComputeId::from_uuid(Uuid::from_u128(5))),
        size: SandboxSize {
            cpu_millis: 1000,
            memory_bytes: 1 << 30,
            disk_bytes: 1 << 30,
        },
        state: SandboxState::Running,
        state_since: NOW,
        stop: None,
        problem: None,
        end: None,
        finished_at: None,
        backend: Some(backend.to_owned()),
        sandbox: None,
        control_key: None,
        lease_until: NOW,
        last_keep_at: None,
        last_activity_at: NOW,
        idle_limit: None,
        hard_limit_at: NOW,
        deadline: false,
        created_at: NOW,
        operation: None,
        results: Vec::new(),
        results_kept: Vec::new(),
        halted_at: None,
    }
}

fn run() -> RequestedBy {
    RequestedBy::Run {
        job: JobId::from_uuid(Uuid::from_u128(6)),
        run: RunId::from_uuid(Uuid::from_u128(7)),
        task: "load".to_owned(),
        repair_pass: 1,
        attempt: 2,
    }
}

fn git() -> RequestedBy {
    RequestedBy::GitOperation {
        copy: Uuid::from_u128(8),
        operation: Uuid::from_u128(9),
        host: "git.example".to_owned(),
        port: 443,
    }
}

fn attempt() -> TaskAttempt {
    TaskAttempt {
        job: JobId::from_uuid(Uuid::from_u128(6)),
        run: RunId::from_uuid(Uuid::from_u128(7)),
        task: "load".to_owned(),
        repair_pass: 1,
        attempt: 2,
    }
}

fn file<'a>(files: &'a IdentityFiles, name: &str) -> Option<&'a str> {
    files
        .files
        .get(&name.parse().unwrap())
        .map(Sensitive::expose)
}

fn removed(files: &IdentityFiles) -> Vec<&str> {
    files.remove.iter().map(FileName::as_str).collect()
}

#[tokio::test]
async fn a_notebook_and_a_run_get_a_token_for_what_they_are_for() {
    let fake = fake(Ok(()), 15);
    for by in [RequestedBy::Notebook(Uuid::from_u128(10)), run()] {
        let sandbox = row(&by, "docker");
        let files = maker(&fake).files(&sandbox, NOW).await.unwrap();
        let token = format!("{}: {by:?}", sandbox.owner);
        assert_eq!(file(&files, "token"), Some(token.as_str()));
        assert_eq!(file(&files, "trust.pem"), Some("the roots"));
        assert_eq!(removed(&files), ["internal-token"]);
        assert_eq!(files.renew_at, NOW + RENEW);
    }
}

#[tokio::test]
async fn a_git_operation_gets_no_token_and_its_own_endpoints() {
    let fake = fake(Ok(()), 15);
    let files = maker(&fake).files(&row(&git(), "docker"), NOW).await;
    let files = files.unwrap();
    assert_eq!(file(&files, "token"), None);
    assert_eq!(removed(&files), ["internal-token", "token"]);
    let endpoints = file(&files, "endpoints.json");
    assert_eq!(endpoints, Some(r#"{"version":1,"endpoints":[]}"#));
    assert_eq!(fake.tokens.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn an_ingest_gets_no_token_and_an_empty_list() {
    let fake = fake(Ok(()), 15);
    let ingest = RequestedBy::Ingest {
        attempt: attempt(),
        hosts: [SourceHost {
            name: "api.example.com".to_owned(),
            port: 443,
        }]
        .into(),
    };
    let files = maker(&fake).files(&row(&ingest, "docker"), NOW).await;
    let files = files.unwrap();
    let names: Vec<&str> = files.files.keys().map(FileName::as_str).collect();
    assert_eq!(names, ["endpoints.json", "trust.pem"]);
    assert_eq!(removed(&files), ["internal-token", "token"]);
    let endpoints = file(&files, "endpoints.json");
    assert_eq!(endpoints, Some(r#"{"version":1,"endpoints":[]}"#));
    assert_eq!(fake.tokens.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_route_gets_a_token_and_only_the_routes_it_names() {
    let fake = fake(Ok(()), 15);
    let mut maker = maker(&fake);
    maker.config.services = vec![
        service(ServiceKind::Connect, "connect", "127.0.0.1", "sc"),
        service(ServiceKind::FlightSql, "flight-sql", "127.0.0.1", "grpc"),
        service(ServiceKind::Gateway, "gateway", "127.0.0.1", "https"),
    ];
    let route = RequestedBy::Route {
        attempt: attempt(),
        routes: [ComputeRoute::FlightSql].into(),
        packages: true,
    };
    let files = maker.files(&row(&route, "docker"), NOW).await.unwrap();
    assert!(file(&files, "token").is_some());
    let endpoints = Endpoints::decode(file(&files, "endpoints.json").unwrap()).unwrap();
    let urls: Vec<&str> = endpoints.list().iter().map(|e| e.url.as_str()).collect();
    assert_eq!(urls, ["grpc://flight-sql:8443"]);
    assert_eq!(fake.tokens.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn endpoints_are_names_with_a_hosts_file_and_addresses_without() {
    let fake = fake(Ok(()), 15);
    for (backend, connect, gateway) in [
        ("docker", "sc://router:8443", "https://gateway:8443"),
        ("local-process", "sc://127.0.0.1:8443", "https://[::1]:8443"),
    ] {
        let files = maker(&fake).files(&row(&run(), backend), NOW).await;
        let files = files.unwrap();
        let endpoints = Endpoints::decode(file(&files, "endpoints.json").unwrap()).unwrap();
        let urls: Vec<&str> = endpoints.list().iter().map(|e| e.url.as_str()).collect();
        assert_eq!(urls, [connect, gateway]);
    }
}

#[tokio::test]
async fn without_a_yes_for_the_owner_no_token_is_made() {
    for error in [
        IdentityError::Refused,
        IdentityError::Unavailable("later".to_owned()),
    ] {
        let fake = fake(Err(error.clone()), 15);
        let answer = maker(&fake).files(&row(&run(), "docker"), NOW).await;
        assert_eq!(answer.err().as_ref(), Some(&error));
        let checked = maker(&fake).check(&row(&run(), "docker")).await;
        assert_eq!(checked, Err(error));
        assert_eq!(fake.tokens.load(Ordering::Relaxed), 0);
    }
    let fake = fake(Ok(()), 15);
    let checked = maker(&fake).check(&row(&run(), "docker")).await;
    assert_eq!(checked, Ok(()));
    assert_eq!(fake.tokens.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_short_token_is_renewed_earlier_and_a_dead_one_is_not_given() {
    let files = maker(&fake(Ok(()), 4));
    let files = files.files(&row(&run(), "docker"), NOW).await.unwrap();
    assert_eq!(files.renew_at, NOW + SignedDuration::from_mins(2));
    let dead = maker(&fake(Ok(()), 0));
    let dead = dead.files(&row(&run(), "docker"), NOW).await;
    assert!(matches!(dead, Err(IdentityError::Unavailable(_))));
}

#[tokio::test]
async fn a_row_that_cannot_be_right_ends_nothing() {
    let maker = maker(&fake(Ok(()), 15));
    let mut no_compute = row(&run(), "docker");
    no_compute.compute = None;
    let mut no_backend = row(&run(), "docker");
    no_backend.backend = None;
    let mut unknown = row(&run(), "docker");
    unknown.requested_by = serde_json::json!({"kind": "app"});
    for sandbox in [no_compute, no_backend, unknown] {
        let answer = maker.files(&sandbox, NOW).await;
        assert!(matches!(answer, Err(IdentityError::Unavailable(_))));
    }
}
