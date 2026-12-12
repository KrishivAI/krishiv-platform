// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The console served from a build directory (development): read per request, never outside the root.

use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::http::{Method, StatusCode};
use axum::routing::get;
use krishiv_platform_api::console::{Console, ConsoleError};
use tower::ServiceExt as _;

const HASHES: &str = r#"{"script-src": ["'sha256-abc+/='"]}"#;

async fn body(app: &Router, path: &str) -> (StatusCode, String) {
    let request = Request::builder()
        .method(Method::GET)
        .uri(path)
        .body(Body::empty())
        .unwrap_or_default();
    let response = app.clone().oneshot(request).await.unwrap_or_default();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap_or_default();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn a_directory_build_is_read_per_request_and_stays_inside()
-> Result<(), Box<dyn std::error::Error>> {
    // Cargo's per-target scratch directory, not the shared system one.
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("console-dir-{}", uuid::Uuid::new_v4()));
    let root = base.join("build");
    std::fs::create_dir_all(root.join("_app/immutable"))?;
    std::fs::write(root.join("fallback.html"), "dir fallback")?;
    std::fs::write(root.join("csp-script-hashes.json"), HASHES)?;
    std::fs::write(root.join("_app/immutable/a.js"), "a1")?;
    std::fs::write(base.join("secret.txt"), "secret")?;

    let api = Router::new().route("/api/v1/version", get(|| async { "version" }));
    let app = Console::dir(&root)?.serve(api);
    assert_eq!(body(&app, "/_app/immutable/a.js").await.1, "a1");
    std::fs::write(root.join("_app/immutable/a.js"), "a2")?;
    assert_eq!(body(&app, "/_app/immutable/a.js").await.1, "a2");
    assert_eq!(body(&app, "/queries").await.1, "dir fallback");
    assert_eq!(body(&app, "/../secret.txt").await.1, "dir fallback");
    assert_eq!(
        body(&app, "/_app/immutable/gone.js").await.0,
        StatusCode::NOT_FOUND
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(base.join("secret.txt"), root.join("leak.txt"))?;
        assert_eq!(body(&app, "/leak.txt").await.1, "dir fallback");
    }
    assert!(matches!(Console::dir(&base), Err(ConsoleError::NoFallback)));
    assert!(matches!(
        Console::dir(&base.join("nowhere")),
        Err(ConsoleError::Dir { .. })
    ));
    std::fs::remove_dir_all(&base)?;
    Ok(())
}
