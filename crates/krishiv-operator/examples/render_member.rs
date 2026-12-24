// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Prints a sample `KrishivCompute` object, then its settings ConfigMap and the Pod and Service
//! [`krishiv_operator::pod::build`] makes for it, as one JSON `List`: the cluster smoke test applies the object and
//! server-side dry-runs the other three (`kubectl apply -f - --dry-run=server`) in a namespace enforcing Pod Security
//! `restricted`.
//!
//! `KRISHIV_SMOKE_NAMESPACE=<namespace> [KRISHIV_SMOKE_ENV_BYTES=<bytes>] cargo run -p krishiv-operator --example
//! render_member`

use std::collections::BTreeMap;
use std::time::SystemTime;

use krishiv_operator::config::OperatorConfig;
use krishiv_operator::pod::{MEMBER_LABEL, build};
use krishiv_operator::settings::{ENGINE_CONF_KEY, Settings, conf_args};
use krishiv_platform_compute_kubernetes::crd::{
    EnvironmentRef, INSTALL_LABEL, KrishivCompute, KrishivComputeSpec, Size, TrustRefs,
};
use krishiv_platform_identity::authority::{AdminTrust, Authority};

/// The operator's configuration for namespace `{ns}`.
fn config(ns: &str) -> String {
    format!(
        r#"
[operator]
install_id = "sk8"
namespace = "{ns}"
image_prefixes = ["ghcr.io/krishiv-ai/"]
operator_image = "ghcr.io/krishiv-ai/krishiv-operator:0.1.0-dev"
collector_image = "ghcr.io/krishiv-ai/krishiv-collector:0.1.0-dev"
engine_min_version = "0.4.0"
"#
    )
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let namespace = std::env::var("KRISHIV_SMOKE_NAMESPACE")
        .map_err(|_| "set KRISHIV_SMOKE_NAMESPACE to the namespace to render for")?;
    let env = std::env::var("KRISHIV_SMOKE_ENV_BYTES")
        .ok()
        .filter(|b| !b.is_empty())
        .map(|b| b.parse::<u64>())
        .transpose()?;
    let mut obj = KrishivCompute::new(
        "m-smoke",
        KrishivComputeSpec {
            member_id: "mem_smoke".to_owned(),
            image: format!("ghcr.io/krishiv-ai/krishiv:0.4.0@sha256:{}", "0".repeat(64)),
            spark_version: "4.2".to_owned(),
            workers: 0,
            managed_by: None,
            size: Size {
                cpu_millis: 1000,
                memory_bytes: 2 << 30,
                ephemeral_storage_bytes: 4 << 30,
            },
            engine_config_ref: "m-smoke-cfg".to_owned(),
            trust: TrustRefs {
                material_ref: "m-smoke-trust".to_owned(),
                member_token_ref: "m-smoke-tok".to_owned(),
                collector_token_ref: "m-smoke-coltok".to_owned(),
            },
            environment_ref: env.map(|unpacked_bytes| EnvironmentRef {
                lock_hash: "0".repeat(64),
                archive_sha256: "0".repeat(64),
                unpacked_bytes,
            }),
            drain_grace_seconds: 30,
            suspend: false,
            suspend_reason: None,
            queue_name: None,
        },
    );
    let config = OperatorConfig::parse(&config(&namespace))?;
    obj.metadata.namespace = Some(namespace);
    obj.metadata.labels = Some(BTreeMap::from([
        (INSTALL_LABEL.to_owned(), "sk8".to_owned()),
        (MEMBER_LABEL.to_owned(), "mem_smoke".to_owned()),
    ]));
    // The API server gives the uid; a dry run needs one only for the owner reference's shape.
    obj.metadata.uid = Some(
        std::env::var("KRISHIV_SMOKE_UID")
            .unwrap_or_else(|_| "00000000-0000-0000-0000-000000000000".to_owned()),
    );
    // The ConfigMap `platformd` writes for every member: its trust settings (`Authority::member_trust`, the
    // `spiffe://` principal keys included) as one `engine.conf`. The smoke test dry-runs it with the Pod, so the
    // API server checks its key.
    let trust = Authority::create("sk8", SystemTime::now())?.member_trust(AdminTrust::Both);
    let text = krishiv_platform_compute_kubernetes::settings::engine_conf(&trust.settings);
    let data = BTreeMap::from([(ENGINE_CONF_KEY.to_owned(), text)]);
    let configmap = serde_json::json!({
        "apiVersion": "v1",
        "kind": "ConfigMap",
        "metadata": {"name": obj.spec.engine_config_ref, "namespace": obj.metadata.namespace},
        "data": data,
    });
    let settings = Settings::Found(data);
    let conf = conf_args(&obj.spec.image, &settings, &config)
        .map_err(|r| format!("settings refused: {r:?}"))?;
    let member = build(&obj, &config, &conf)?;
    obj.metadata.uid = None;
    let list = serde_json::json!({
        "apiVersion": "v1",
        "kind": "List",
        "items": [obj, configmap, member.pod, member.service],
    });
    println!("{}", serde_json::to_string_pretty(&list)?);
    Ok(())
}
