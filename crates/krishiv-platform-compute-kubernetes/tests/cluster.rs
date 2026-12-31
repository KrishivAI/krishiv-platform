// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`KubeApi`] against a stub API server: the request of every call, and what each answer becomes.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::pending;
use std::sync::{Arc, Mutex, PoisonError};

use http::{Request, Response};
use krishiv_platform_compute_kubernetes::cluster::{ApiError, Cluster, KubeApi};
use krishiv_platform_compute_kubernetes::engine_cluster::{
    KrishivCluster, KrishivClusterSpec, PodSettings, Resources,
};
use kube::Client;
use kube::client::Body;
use serde_json::{Value, json};
use tower::service_fn;

/// One request the server saw: method, path, query, body.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    body: String,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A server that answers every request with `code` and `answer`.
fn server(code: u16, answer: Value) -> (KubeApi, Log) {
    let log = Log::default();
    let seen = log.clone();
    let service = service_fn(move |request: Request<Body>| {
        let seen = seen.clone();
        let answer = answer.to_string().into_bytes();
        async move {
            let (parts, body) = request.into_parts();
            let body = body.collect_bytes().await.unwrap_or_default();
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    query: parts.uri.query().unwrap_or_default().to_owned(),
                    body: String::from_utf8_lossy(&body).into_owned(),
                });
            // A ConfigMap or Secret apply reads the answer as its own kind.
            let applied = code < 300 && parts.method != http::Method::GET;
            let answer = match parts.uri.path() {
                path if applied && path.contains("/configmaps/") => core("ConfigMap"),
                path if applied && path.contains("/secrets/") => core("Secret"),
                _ => answer,
            };
            let mut response = Response::new(Body::from(answer));
            if let Ok(status) = http::StatusCode::from_u16(code) {
                *response.status_mut() = status;
            }
            Ok::<_, Infallible>(response)
        }
    });
    (KubeApi::new(Client::new(service, "other")), log)
}

fn core(kind: &str) -> Vec<u8> {
    json!({ "apiVersion": "v1", "kind": kind, "metadata": { "name": "x" } })
        .to_string()
        .into_bytes()
}

fn status(code: u16) -> Value {
    json!({
        "apiVersion": "v1", "kind": "Status", "status": "Failure",
        "message": "said no", "reason": "No", "code": code,
    })
}

fn requests(log: &Log) -> Vec<Seen> {
    log.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

fn object() -> KrishivCluster {
    let mut object = KrishivCluster::new(
        "kc-1",
        KrishivClusterSpec {
            version: "0.4.0".to_owned(),
            image: Some("i:0.4.0@sha256:00".to_owned()),
            resources: Resources::new(1, 2, 3),
            auth_secret: None,
            trust_secret: Some("t".to_owned()),
            member_token_secret: Some("k".to_owned()),
            settings_config_map: Some("c".to_owned()),
            suspend: false,
            suspend_reason: None,
            drain_grace_seconds: 1,
            settings: BTreeMap::new(),
            pod: PodSettings::default(),
        },
    );
    object.metadata.namespace = Some("ns".to_owned());
    object
}

const COMPUTES: &str = "/apis/cluster.krishiv.ai/v1alpha1/namespaces/ns/krishivclusters";

#[tokio::test]
async fn an_object_is_read_listed_by_its_install_and_a_missing_one_is_none() {
    let found = serde_json::to_value(object()).unwrap_or_default();
    let (api, log) = server(200, found.clone());
    let read = api.compute("ns", "kc-1").await;
    assert_eq!(read.map(|o| o.map(|o| o.spec)), Ok(Some(object().spec)));
    assert_eq!(requests(&log)[0].path, format!("{COMPUTES}/kc-1"));

    let list = json!({
        "apiVersion": "cluster.krishiv.ai/v1alpha1", "kind": "KrishivClusterList",
        "metadata": {}, "items": [found],
    });
    let (api, log) = server(200, list);
    assert_eq!(api.computes("ns", "i-1").await.map(|l| l.len()), Ok(1));
    let asked = &requests(&log)[0];
    assert_eq!(asked.path, COMPUTES);
    assert!(
        asked
            .query
            .contains("labelSelector=krishiv.ai%2Finstall%3Di-1"),
        "{}",
        asked.query
    );

    let (api, _) = server(404, status(404));
    assert_eq!(
        api.compute("ns", "kc-1").await.map(|o| o.is_none()),
        Ok(true)
    );
}

#[tokio::test]
async fn an_answer_of_the_server_keeps_its_code_and_message() {
    let (api, _) = server(403, status(403));
    let refused = ApiError::Status {
        code: 403,
        message: "said no".to_owned(),
    };
    assert_eq!(
        api.compute("ns", "kc-1").await.map(drop),
        Err(refused.clone())
    );
    assert_eq!(
        api.computes("ns", "i").await.map(drop),
        Err(refused.clone())
    );
    assert_eq!(api.apply_compute(&object()).await, Err(refused.clone()));
    assert_eq!(api.delete_compute("ns", "kc-1").await, Err(refused.clone()));
    let owner = BTreeMap::new();
    let config = api.delete_config("ns", "c", &owner).await;
    assert_eq!(config, Err(refused.clone()));
    let secret = api.delete_secret("ns", "s", &owner).await;
    assert_eq!(secret, Err(refused));
}

#[tokio::test]
async fn an_apply_forces_the_platform_field_manager() {
    let labels = BTreeMap::from([("a".to_owned(), "b".to_owned())]);
    let data = BTreeMap::from([("k".to_owned(), "v".to_owned())]);
    let (api, log) = server(200, serde_json::to_value(object()).unwrap_or_default());
    assert_eq!(api.apply_compute(&object()).await, Ok(()));
    assert_eq!(
        api.apply_config("ns", "c", &labels, data.clone()).await,
        Ok(())
    );
    assert_eq!(api.apply_secret("ns", "s", &labels, data).await, Ok(()));
    let asked = requests(&log);
    let paths: Vec<&str> = asked.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            &format!("{COMPUTES}/kc-1"),
            "/api/v1/namespaces/ns/configmaps/c",
            "/api/v1/namespaces/ns/secrets/s",
        ]
    );
    for r in &asked {
        assert_eq!(r.method, "PATCH");
        assert!(r.query.contains("fieldManager=platformd"), "{}", r.query);
        assert!(r.query.contains("force=true"), "{}", r.query);
    }
    let secret: Value = serde_json::from_str(&asked[2].body).unwrap_or_default();
    assert_eq!(secret["type"], "Opaque");
    assert_eq!(secret["stringData"]["k"], "v");
    assert_eq!(secret["metadata"]["labels"]["a"], "b");
    let config: Value = serde_json::from_str(&asked[1].body).unwrap_or_default();
    assert_eq!(config["data"]["k"], "v");
}

#[tokio::test]
async fn a_delete_of_a_missing_object_succeeds_and_a_compute_goes_after_its_pod() {
    let (api, log) = server(404, status(404));
    assert_eq!(api.delete_compute("ns", "kc-1").await, Ok(()));
    let owner = BTreeMap::new();
    assert_eq!(api.delete_config("ns", "c", &owner).await, Ok(()));
    assert_eq!(api.delete_secret("ns", "s", &owner).await, Ok(()));
    let asked = requests(&log);
    let methods: Vec<&str> = asked.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["DELETE", "GET", "GET"]);
    assert!(asked[0].body.contains("Foreground"), "{}", asked[0].body);
}

#[tokio::test]
async fn a_secret_or_config_is_deleted_only_with_its_owners_labels() {
    let held = json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
        "metadata": { "name": "x", "uid": "u-1", "labels": { "a": "b", "c": "d" } },
    });
    let owner = |value: &str| BTreeMap::from([("a".to_owned(), value.to_owned())]);
    for (value, methods) in [("b", vec!["GET", "DELETE"]), ("other", vec!["GET"])] {
        for secret in [true, false] {
            let (api, log) = server(200, held.clone());
            let done = if secret {
                api.delete_secret("ns", "x", &owner(value)).await
            } else {
                api.delete_config("ns", "x", &owner(value)).await
            };
            assert_eq!(done, Ok(()));
            let asked = requests(&log);
            let kind = if secret { "secrets" } else { "configmaps" };
            let path = format!("/api/v1/namespaces/ns/{kind}/x");
            assert!(asked.iter().all(|r| r.path == path));
            let did: Vec<&str> = asked.iter().map(|r| r.method.as_str()).collect();
            assert_eq!(did, methods);
            // Only the one whose labels were read, not one made in between.
            if let Some(delete) = asked.get(1) {
                assert!(delete.body.contains(r#""uid":"u-1""#), "{}", delete.body);
                assert!(!delete.body.contains("Foreground"), "{}", delete.body);
            }
        }
    }
}

#[tokio::test(start_paused = true)]
async fn no_answer_is_a_lost_call() {
    let silent = service_fn(|_: Request<Body>| pending::<Result<Response<Body>, Infallible>>());
    let api = KubeApi::new(Client::new(silent, "other"));
    assert_eq!(
        api.compute("ns", "kc-1").await.map(drop),
        Err(ApiError::Lost("no answer in 30s".to_owned()))
    );
    let broken = service_fn(|_: Request<Body>| async {
        Err::<Response<Body>, _>(std::io::Error::other("connection reset"))
    });
    let api = KubeApi::new(Client::new(broken, "other"));
    let lost = api.delete_secret("ns", "s", &BTreeMap::new()).await;
    assert!(
        matches!(&lost, Err(ApiError::Lost(why)) if why.contains("connection reset")),
        "{lost:?}"
    );
    assert!(format!("{api:?}").starts_with("KubeApi"));
}

#[tokio::test]
async fn an_installs_namespaces_are_listed_and_ones_labels_read() {
    let meta = json!({ "name": "org-a", "labels": { "krishiv.ai/org": "a" } });
    let one = json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata", "metadata": meta,
    });
    let (api, log) = server(200, one.clone());
    let labels = BTreeMap::from([("krishiv.ai/org".to_owned(), "a".to_owned())]);
    assert_eq!(api.namespace_labels("org-a").await, Ok(Some(labels)));
    assert_eq!(requests(&log)[0].path, "/api/v1/namespaces/org-a");
    let (api, _) = server(404, status(404));
    assert_eq!(api.namespace_labels("org-a").await, Ok(None));

    let list = json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadataList",
        "metadata": {}, "items": [one],
    });
    let (api, log) = server(200, list);
    let labels = BTreeMap::from([("krishiv.ai/org".to_owned(), "a".to_owned())]);
    let found = api.namespaces("i-1").await;
    assert_eq!(found, Ok(vec![("org-a".to_owned(), labels)]));
    let asked = &requests(&log)[0];
    assert_eq!(asked.path, "/api/v1/namespaces");
    assert!(
        asked
            .query
            .contains("labelSelector=krishiv.ai%2Finstall%3Di-1"),
        "{}",
        asked.query
    );
    // An install that cannot be asked is not one without namespaces.
    let (api, _) = server(403, status(403));
    assert!(api.namespaces("i-1").await.is_err());
}
