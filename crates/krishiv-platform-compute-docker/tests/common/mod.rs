// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What both test files share: ids, specs, trust material, a test directory, the suite's pause and inspection.

#![expect(dead_code, reason = "each test file uses part of it")]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use krishiv_platform_compute_backend::{
    BackendError, BackendRef, EngineArtifact, MemberId, MemberSize, MemberSpec, MemberToken,
    TrustMaterial,
};
use krishiv_platform_compute_conformance::{Inspect, Pause};
use krishiv_platform_compute_docker::DockerBackend;
use krishiv_platform_compute_docker::ReadyProbe;
use krishiv_platform_compute_docker::engine::Engine;
use serde_json::Value;
use uuid::Uuid;

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error>>;

/// A new id: the time, the pid and a counter.
pub(crate) fn fresh() -> Uuid {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let n = u128::from(NEXT.fetch_add(1, Ordering::Relaxed));
    Uuid::from_u128((nanos << 32) ^ (u128::from(std::process::id()) << 16) ^ n)
}

pub(crate) fn trust(tag: &str) -> TrustMaterial {
    TrustMaterial {
        verification_keys: format!("{{\"keys\":\"{tag}\"}}"),
        certificate_pem: format!("CERT {tag}"),
        private_key_pem: format!("KEY {tag}"),
        client_ca_pem: format!("CA {tag}"),
        member_token: MemberToken::new(format!("TOKEN {tag}")),
    }
}

pub(crate) fn spec(image: &str) -> MemberSpec {
    MemberSpec {
        member_id: MemberId(fresh()),
        org_id: fresh(),
        workspace_id: fresh(),
        compute_id: fresh(),
        owner_id: Uuid::from_u128(9),
        size: MemberSize {
            name: "small".into(),
            cpu_millis: 500,
            memory_bytes: 128 << 20,
        },
        engine_version: "0.3.1".into(),
        engine: EngineArtifact::Image(image.to_owned()),
        spark_version: "4.2".into(),
        engine_config: vec![("krishiv.sql.shuffle.partitions".into(), "8".into())],
        resource_groups: None,
        environment_ref: None,
        run_as: None,
        trust: trust("one"),
    }
}

/// A test's own directory, removed when it ends.
pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub(crate) fn new() -> Result<Self, std::io::Error> {
        let dir = std::env::temp_dir().join(format!("krishiv-docker-{}", fresh()));
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct Sleep(pub Duration);

impl Pause for Sleep {
    async fn pause(&self) {
        tokio::time::sleep(self.0).await;
    }

    fn start_refused(&self, step: &'static str, error: &BackendError) {
        eprintln!("{step}: refused, tried again: {error}");
    }
}

/// Reads the identity files from the host and the container's process from the engine.
pub(crate) struct Files<'a, E, P>(pub &'a DockerBackend<E, P>);

impl<E: Engine, P: ReadyProbe> Inspect for Files<'_, E, P> {
    async fn trust(&self, r: &BackendRef) -> Option<TrustMaterial> {
        let member = r.get("member").and_then(Value::as_str)?;
        let dir = self.0.config().root.join(member).join("identity");
        let read = |name: &str| fs::read_to_string(dir.join(name)).ok();
        Some(TrustMaterial {
            verification_keys: read("verification-keys.json")?,
            certificate_pem: read("cert.pem")?,
            private_key_pem: read("key.pem")?,
            client_ca_pem: read("client-ca.pem")?,
            member_token: MemberToken::new(read("token")?),
        })
    }

    async fn process(&self, r: &BackendRef) -> Option<String> {
        let info = self.0.container(r).await.ok().flatten()?;
        info.pid.map(|p| format!("{}/{p}", info.id))
    }
}
