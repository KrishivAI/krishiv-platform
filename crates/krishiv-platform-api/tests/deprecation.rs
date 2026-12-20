// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A deprecated operation (`api.md` section 4 rule 3) says so on every answer, a refusal included, with
//! `Deprecation` and `Sunset`; no other operation carries either.

use std::error::Error;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use krishiv_platform_api::{
    ApiRouter, Audit, Credential, FrameConfig, Listener, Method, RouteEntry, RouteTable,
};
use tower::ServiceExt;

static OLD: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/old",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.deprecated("0.2.0", "2027-01-05", Some("2027-12-31"));

static NO_SUNSET: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/older",
    Credential::Public,
    Audit::ReadNotRecorded,
)
.deprecated("0.2.0", "2027-01-05", None);

static NEW: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/me/new",
    Credential::Public,
    Audit::ReadNotRecorded,
);

#[tokio::test]
async fn a_deprecated_operation_carries_both_headers_and_no_other_does()
-> Result<(), Box<dyn Error>> {
    let table = RouteTable::new(vec![&OLD, &NO_SUNSET, &NEW]).map_err(|p| format!("{p:?}"))?;
    let app = ApiRouter::new(table, Listener::Public)
        .mount(&OLD, || async { StatusCode::FORBIDDEN })?
        .mount(&NO_SUNSET, || async { StatusCode::OK })?
        .mount(&NEW, || async { StatusCode::OK })?
        .finish((), FrameConfig::default())?;

    let cases = [
        (
            "/api/v1/me/old",
            Some("@1799107200"),
            Some("Fri, 31 Dec 2027 23:59:59 GMT"),
        ),
        ("/api/v1/me/older", Some("@1799107200"), None),
        ("/api/v1/me/new", None, None),
    ];
    for (path, deprecation, sunset) in cases {
        let request = Request::get(path).body(Body::empty())?;
        let answer = app.clone().oneshot(request).await?;
        let header = |name: &str| answer.headers().get(name).map(|v| v.to_str()).transpose();
        assert_eq!(header("deprecation")?, deprecation, "{path}");
        assert_eq!(header("sunset")?, sunset, "{path}");
    }
    Ok(())
}
