// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The committed CRD is current (TA2.6: generated from the Rust types, committed in the CRD chart, regenerated
//! and compared by CI). A change to `crd.rs` that changes the schema fails here until the file is regenerated:
//!
//! ```text
//! KRISHIV_PLATFORM_BLESS=1 cargo nextest run -p krishiv-platform-compute-kubernetes --test crd
//! ```
//!
//! The file is JSON, which every YAML reader (and so Helm and `kubectl`) reads, behind one comment line. It sits in
//! the chart's `files/`, so Helm never renders it as a template; `templates/crd.yaml` checks its revision and
//! emits it.

use std::path::PathBuf;

use krishiv_platform_compute_kubernetes::crd::{self, KrishivCompute};
use kube::CustomResourceExt;

const BLESS: &str = "KRISHIV_PLATFORM_BLESS";
const FILE: &str = "charts/krishiv-crds/files/krishivcomputes.yaml";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn text() -> Result<String, String> {
    let mut v = serde_json::to_value(KrishivCompute::crd()).map_err(|e| e.to_string())?;
    let meta = v
        .get_mut("metadata")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or("the CRD has no metadata")?;
    meta.insert(
        "annotations".to_owned(),
        serde_json::json!({
            // `helm upgrade` and `helm uninstall` never delete the kind and so every object of it.
            "helm.sh/resource-policy": "keep",
            // Read by the CRD chart's upgrade check: a CRD is never replaced by a lower revision (#190, F11).
            (crd::CRD_REVISION_ANNOTATION): crd::CRD_REVISION.to_string(),
        }),
    );
    let body = serde_json::to_string_pretty(&v).map_err(|e| e.to_string())?;
    Ok(format!(
        "# SPDX-License-Identifier: AGPL-3.0-only\n# Copyright 2026 Krishiv authors\n\
         # Generated from crates/krishiv-platform-compute-kubernetes/src/crd.rs; do not edit (tests/crd.rs).\n{body}\n"
    ))
}

#[test]
fn the_committed_crd_is_current() -> Result<(), String> {
    let text = text()?;
    let path = root().join(FILE);
    if std::env::var_os(BLESS).is_some() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        return std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()));
    }
    let committed =
        std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if committed == text {
        Ok(())
    } else {
        Err(format!(
            "{FILE} is not what crd.rs generates; regenerate it with \
             `{BLESS}=1 cargo nextest run -p krishiv-platform-compute-kubernetes --test crd` and commit it"
        ))
    }
}
