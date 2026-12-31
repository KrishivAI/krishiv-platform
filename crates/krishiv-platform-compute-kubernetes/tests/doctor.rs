// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Definition`] against a stub API server.

use std::convert::Infallible;

use http::{Request, Response};
use krishiv_platform_compute_backend::InstallId;
use krishiv_platform_compute_kubernetes::doctor::Definition;
use krishiv_platform_compute_kubernetes::engine_cluster::CRD_REVISION;
use krishiv_platform_compute_kubernetes::placement::{NamespacePrefix, Placement};
use krishiv_platform_types::doctor::{Check, CheckStatus};
use kube::Client;
use kube::client::Body;
use serde_json::{Value, json};
use tower::service_fn;
use uuid::Uuid;

type Answer = (u16, Value);

const INSTALL: InstallId = InstallId(Uuid::from_u128(7));

/// Answers the list of computes with `list` and the get of the definition with `definition`.
async fn check(list: Answer, definition: Answer) -> (CheckStatus, &'static str) {
    let shared = Placement::Shared {
        namespace: "ns".to_owned(),
    };
    check_in(shared, None, refused(403), list, definition).await
}

/// [`check`] for `placement`; the list of [`INSTALL`]'s namespaces is answered with `namespaces`.
async fn check_in(
    placement: Placement,
    install: Option<InstallId>,
    namespaces: Answer,
    list: Answer,
    definition: Answer,
) -> (CheckStatus, &'static str) {
    let service = service_fn(move |request: Request<Body>| {
        let (code, answer) = if request.uri().path().contains("/customresourcedefinitions/") {
            definition.clone()
        } else if request.uri().path() == "/api/v1/namespaces" {
            // As the API server: only those with the asked label.
            let asked = request.uri().query().unwrap_or_default();
            if namespaces.0 != 200 || asked.contains(&INSTALL.0.to_string()) {
                namespaces.clone()
            } else {
                (200, none())
            }
        } else if !request.uri().path().contains("/namespaces/ns") {
            refused(404)
        } else {
            list.clone()
        };
        async move {
            let mut response = Response::new(Body::from(answer.to_string().into_bytes()));
            if let Ok(status) = http::StatusCode::from_u16(code) {
                *response.status_mut() = status;
            }
            Ok::<_, Infallible>(response)
        }
    });
    let finding = Definition::new(Client::new(service, "other"), placement, install)
        .run()
        .await;
    (finding.status, finding.reason)
}

fn none() -> Value {
    json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadataList", "metadata": {},
        "items": [],
    })
}

fn refused(code: u16) -> Answer {
    let status = json!({
        "apiVersion": "v1", "kind": "Status", "status": "Failure",
        "message": "said no", "reason": "No", "code": code,
    });
    (code, status)
}

fn listed() -> Answer {
    let list = json!({
        "apiVersion": "cluster.krishiv.ai/v1alpha1", "kind": "KrishivClusterList",
        "metadata": {}, "items": [],
    });
    (200, list)
}

fn defined(revision: Option<u32>) -> Answer {
    let annotations = revision.map(|r| json!({ "krishiv.ai/crd-revision": r.to_string() }));
    let definition = json!({
        "apiVersion": "apiextensions.k8s.io/v1", "kind": "CustomResourceDefinition",
        "metadata": { "name": "krishivclusters.cluster.krishiv.ai", "annotations": annotations },
        "spec": {
            "group": "cluster.krishiv.ai", "scope": "Namespaced",
            "names": { "kind": "KrishivCluster", "plural": "krishivclusters" },
            "versions": [],
        },
    });
    (200, definition)
}

#[tokio::test]
async fn the_revision_of_the_definition_must_not_be_older() {
    for revision in [CRD_REVISION, CRD_REVISION + 1] {
        let (status, reason) = check(listed(), defined(Some(revision))).await;
        assert_eq!(status, CheckStatus::Ok, "{reason}");
    }
    for revision in [Some(CRD_REVISION - 1), None] {
        let (status, reason) = check(listed(), defined(revision)).await;
        assert_eq!(status, CheckStatus::Failure, "{reason}");
        assert!(reason.contains("older"), "{reason}");
    }
}

#[tokio::test]
async fn a_cluster_that_does_not_serve_or_admit_is_a_failure() {
    for (code, word) in [
        (404, "does not serve"),
        (403, "refuses"),
        (500, "did not answer"),
    ] {
        let (status, reason) = check(refused(code), refused(code)).await;
        assert_eq!(status, CheckStatus::Failure, "{reason}");
        assert!(reason.contains(word), "{code}: {reason}");
    }
}

#[tokio::test]
async fn a_revision_platformd_may_not_read_is_left_to_the_chart() {
    let (status, reason) = check(listed(), refused(403)).await;
    assert_eq!(status, CheckStatus::Ok, "{reason}");
    assert!(reason.contains("preflight"), "{reason}");
    let (status, reason) = check(listed(), refused(500)).await;
    assert_eq!(status, CheckStatus::Warning, "{reason}");
}

#[tokio::test]
async fn with_a_namespace_per_organization_it_asks_in_one_of_them() -> Result<(), String> {
    let prefix = NamespacePrefix::parse("ns-").map_err(|e| e.to_string())?;
    let placement = Placement::PerOrganization { prefix };
    let org = Uuid::from_u128(1);
    let named = |name: &str| {
        let labels = json!({ "krishiv.ai/org": org.to_string() });
        let list = json!({
            "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadataList", "metadata": {},
            "items": [{
                "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
                "metadata": { "name": name, "labels": labels },
            }],
        });
        (200, list)
    };
    let own = placement.namespace(org);
    let ours = Some(INSTALL);
    for (install, namespaces, status, word) in [
        (ours, named(&own), CheckStatus::Ok, "current"),
        // Of an earlier prefix, or with another organization's label.
        (ours, named("ns-a"), CheckStatus::Warning, "no organization"),
        // Another install's, with the same prefix.
        (
            Some(InstallId(Uuid::from_u128(8))),
            named(&own),
            CheckStatus::Warning,
            "no organization",
        ),
        (None, named(&own), CheckStatus::Warning, "install's id"),
        (ours, refused(403), CheckStatus::Failure, "refuses"),
        (ours, refused(500), CheckStatus::Failure, "did not answer"),
    ] {
        let defined = defined(Some(CRD_REVISION));
        let (got, reason) =
            check_in(placement.clone(), install, namespaces, listed(), defined).await;
        assert_eq!(got, status, "{reason}");
        assert!(reason.contains(word), "{reason}");
    }
    Ok(())
}
