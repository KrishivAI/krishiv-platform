// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! `platformd probe --ready` against the real ops router (no database): ready, not ready, nothing listening, an
//! answer that is not HTTP, a silent listener, and the binary's exit codes.

use std::error::Error;
use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_api::serve::{OpsProbe, ProbeFuture, ops_entries, ops_router, serve_tcp};
use krishiv_platform_api::{FrameConfig, RouteTable};
use platformd::probe::{ProbeError, ops_addr, ready};
use platformd::serve::LISTEN_OPS;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn Error>>;

const WAIT: Duration = Duration::from_secs(5);

struct Probe {
    ready: bool,
}

impl OpsProbe for Probe {
    fn ready(&self) -> ProbeFuture<'_, bool> {
        Box::pin(async move { self.ready })
    }

    fn metrics(&self) -> ProbeFuture<'_, String> {
        Box::pin(async { String::new() })
    }
}

/// An ops listener on a free loopback port answering `ready`; it serves until the test's runtime ends.
async fn ops_listener(ready: bool) -> Result<SocketAddr, Box<dyn Error>> {
    let table = RouteTable::new(ops_entries()).map_err(|p| format!("{p:?}"))?;
    let router = ops_router(table, Arc::new(Probe { ready }), FrameConfig::default())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_tcp(listener, router, std::future::pending::<()>()));
    Ok(addr)
}

#[tokio::test]
async fn a_ready_listener_is_ready_and_a_not_ready_one_is_not() -> TestResult {
    assert!(ready(ops_listener(true).await?, WAIT).await?);
    assert!(!ready(ops_listener(false).await?, WAIT).await?);
    Ok(())
}

#[tokio::test]
async fn nothing_listening_is_an_error() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    drop(listener);
    let err = ready(addr, WAIT).await.err().ok_or("no error")?;
    assert!(matches!(err, ProbeError::Io { .. }), "{err}");
    Ok(())
}

/// A listener that reads the request, writes `answer` to each connection, then closes it.
async fn answering(answer: &'static [u8]) -> Result<SocketAddr, Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut request = [0_u8; 512];
            let _ = stream.read(&mut request).await;
            let _ = stream.write_all(answer).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok(addr)
}

#[tokio::test]
async fn an_answer_that_is_not_http_is_an_error() -> TestResult {
    for answer in [
        &b"SSH-2.0-OpenSSH_9.6\r\n"[..],
        b"",
        b"HTTP/1.1 200 OK",
        &[b'x'; 2048],
    ] {
        let err = ready(answering(answer).await?, WAIT)
            .await
            .err()
            .ok_or("no error")?;
        assert!(matches!(err, ProbeError::NotHttp(_)), "{err}");
    }
    Ok(())
}

#[tokio::test]
async fn a_silent_listener_times_out() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let err = ready(addr, Duration::from_millis(200))
        .await
        .err()
        .ok_or("no error")?;
    assert!(matches!(err, ProbeError::Timeout(_)), "{err}");
    drop(listener);
    Ok(())
}

#[test]
fn the_ops_address_comes_from_its_variable() -> TestResult {
    let var =
        |value: &'static str| move |name: &str| (name == LISTEN_OPS).then(|| value.to_owned());
    assert_eq!(ops_addr(var("127.0.0.1:8471"))?, "127.0.0.1:8471".parse()?);
    assert_eq!(ops_addr(var("0.0.0.0:8471"))?, "127.0.0.1:8471".parse()?);
    assert_eq!(ops_addr(var("[::]:8471"))?, "[::1]:8471".parse()?);
    for err in [ops_addr(|_| None), ops_addr(var("localhost:8471"))] {
        let err = err.err().ok_or("no error")?;
        assert!(
            matches!(err, ProbeError::Config(_)) && err.to_string().contains(LISTEN_OPS),
            "{err}"
        );
    }
    Ok(())
}

/// The binary's exit code for `args` with `KRISHIV_LISTEN_OPS` set to `ops` (or unset).
fn exit_code(args: &[&str], ops: Option<SocketAddr>) -> Result<Option<i32>, Box<dyn Error>> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_platformd"));
    command.args(args).env_remove(LISTEN_OPS);
    if let Some(ops) = ops {
        command.env(LISTEN_OPS, ops.to_string());
    }
    Ok(command.output()?.status.code())
}

#[tokio::test]
async fn the_binary_exits_0_when_ready_1_when_not_and_2_on_misuse() -> TestResult {
    let (up, down) = (ops_listener(true).await?, ops_listener(false).await?);
    let (up_code, down_code) = tokio::task::spawn_blocking(move || {
        Ok::<_, String>((
            exit_code(&["probe", "--ready"], Some(up)).map_err(|e| e.to_string())?,
            exit_code(&["probe", "--ready"], Some(down)).map_err(|e| e.to_string())?,
        ))
    })
    .await??;
    assert_eq!((up_code, down_code), (Some(0), Some(1)));
    assert_eq!(exit_code(&["probe", "--ready"], None)?, Some(1));
    assert_eq!(exit_code(&["probe"], None)?, Some(2));
    assert_eq!(exit_code(&["probe", "--ready", "--extra"], None)?, Some(2));
    Ok(())
}
