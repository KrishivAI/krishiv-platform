// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The public listener's caller address on a real socket: [`serve_tcp`] gives each request its TCP peer as
//! `ConnectInfo<SocketAddr>`; without a rule a forwarded header changes nothing; with [`Forwarded`] the caller's
//! address comes from the trusted proxies' entries, and a request that did not pass through them (a short header,
//! or a TCP peer outside the proxies' networks) is refused.

use std::error::Error;
use std::net::SocketAddr;
use std::num::NonZeroUsize;

use axum::Router;
use axum::extract::connect_info::ConnectInfo;
use axum::http::HeaderName;
use axum::routing::get;
use krishiv_platform_api::forwarded::{Forwarded, ProxyNetwork};
use krishiv_platform_api::serve::serve_tcp;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

type TestResult = Result<(), Box<dyn Error>>;

/// A router that answers the request's `ConnectInfo<SocketAddr>` address.
fn echo() -> Router {
    Router::new().route(
        "/peer",
        get(|ConnectInfo(peer): ConnectInfo<SocketAddr>| async move { peer.ip().to_string() }),
    )
}

/// Serves `router` on a fresh local port until the returned sender is dropped.
async fn serve(
    router: Router,
) -> Result<(SocketAddr, tokio::sync::oneshot::Sender<()>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(serve_tcp(listener, router, async {
        let _ = stopped.await;
    }));
    Ok((addr, stop))
}

/// One `GET /peer` with `extra` header lines: the status code and the whole answer.
async fn peer(addr: SocketAddr, extra: &str) -> Result<(u16, String), Box<dyn Error>> {
    let mut stream = TcpStream::connect(addr).await?;
    stream
        .write_all(
            format!("GET /peer HTTP/1.1\r\nHost: localhost\r\n{extra}Connection: close\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer).await?;
    let code = answer
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Ok((code, answer))
}

fn body(answer: &str) -> &str {
    answer.split("\r\n\r\n").nth(1).unwrap_or("")
}

#[tokio::test]
async fn without_a_rule_the_tcp_peer_is_the_address() -> TestResult {
    let (addr, _stop) = serve(echo()).await?;
    let (code, answer) = peer(addr, "X-Forwarded-For: 203.0.113.7\r\n").await?;
    assert_eq!(code, 200, "{answer}");
    // A caller's own header is ignored.
    assert_eq!(body(&answer), "127.0.0.1");
    Ok(())
}

#[tokio::test]
async fn behind_trusted_proxies_the_caller_comes_from_their_entries() -> TestResult {
    let two = NonZeroUsize::new(2).ok_or("two")?;
    // The test's client connects from 127.0.0.1: the innermost proxy.
    let rule = Forwarded::new(
        HeaderName::from_static(Forwarded::DEFAULT_HEADER),
        two,
        vec!["127.0.0.0/8".parse()?],
    );
    let (addr, _stop) = serve(rule.apply(echo())).await?;
    // The caller wrote 198.51.100.9; the outer proxy appended 203.0.113.7, the inner one 10.0.0.2.
    let (code, answer) = peer(
        addr,
        "X-Forwarded-For: 198.51.100.9, 203.0.113.7\r\nX-Forwarded-For: 10.0.0.2\r\n",
    )
    .await?;
    assert_eq!(code, 200, "{answer}");
    assert_eq!(body(&answer), "203.0.113.7");

    // A header with fewer entries than trusted proxies (none at all, or past one proxy only): refused in the one
    // error shape, never the proxy's address.
    for extra in ["", "X-Forwarded-For: 203.0.113.7\r\n"] {
        let (code, answer) = peer(addr, extra).await?;
        assert_eq!(code, 400, "{answer}");
        assert!(answer.contains("\"invalid_request\""), "{answer}");
        assert!(
            answer.to_ascii_lowercase().contains("x-request-id:"),
            "{answer}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_peer_outside_the_proxy_networks_is_refused() -> TestResult {
    // A caller that reaches the listener directly and writes the entries itself: its peer is no proxy's.
    let networks: Vec<ProxyNetwork> = vec!["10.0.0.0/8".parse()?, "::1".parse()?];
    let rule = Forwarded::new(
        HeaderName::from_static(Forwarded::DEFAULT_HEADER),
        NonZeroUsize::MIN,
        networks,
    );
    let (addr, _stop) = serve(rule.apply(echo())).await?;
    let (code, answer) = peer(addr, "X-Forwarded-For: 203.0.113.7\r\n").await?;
    assert_eq!(code, 400, "{answer}");
    assert!(answer.contains("\"invalid_request\""), "{answer}");
    assert!(answer.contains("trusted proxy"), "{answer}");
    Ok(())
}

#[tokio::test]
async fn a_router_without_a_peer_is_refused() -> TestResult {
    use tower::ServiceExt;
    let rule = Forwarded::new(
        HeaderName::from_static(Forwarded::DEFAULT_HEADER),
        NonZeroUsize::MIN,
        vec!["0.0.0.0/0".parse()?],
    );
    let request = axum::http::Request::get("/peer")
        .header("x-forwarded-for", "203.0.113.7")
        .body(axum::body::Body::empty())?;
    let answer = rule.apply(echo()).oneshot(request).await?;
    assert_eq!(answer.status(), 400);
    Ok(())
}
