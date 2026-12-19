// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One HTTP/1.1 listener with a bound on everything a client can hold.

use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use krishiv_platform_types::log::Cause;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

use crate::send_limit::SendLimit;

/// The bytes a connection buffers, and with that the longest request head. A ticket has at most 4 KiB. Anybody can
/// send a head without a ticket, so this times the connections is memory that needs no right.
const BUFFER: usize = 64 * 1024;

/// The pause after an accept that failed, for want of descriptors for instance.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

/// The bounds of a listener.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Connections open at once.
    pub(crate) connections: usize,
    /// A request's head, and the time between two requests.
    pub(crate) header: Duration,
    /// The sending of an answer.
    pub(crate) answer: Duration,
    /// What is running at a stop.
    pub(crate) stop: Duration,
}

/// Serves `router` until `stopping` is true. Then it accepts nobody, lets the running requests end, and after
/// `limits.stop` closes what is left.
pub(crate) async fn serve(
    listener: TcpListener,
    router: Router,
    limits: Limits,
    mut stopping: watch::Receiver<bool>,
) {
    let places = Arc::new(Semaphore::new(limits.connections));
    let mut open = JoinSet::new();
    loop {
        tokio::select! {
            () = stopped(&mut stopping) => break,
            (stream, place) = next(&listener, &places) => {
                open.spawn(connection(stream, place, router.clone(), limits, stopping.clone()));
            }
            Some(_) = open.join_next() => {}
        }
    }
    drop(listener);
    let all = async { while open.join_next().await.is_some() {} };
    if timeout(limits.stop, all).await.is_err() {
        tracing::warn!(
            cause = %Cause::new("open connections: ").number(open.len()),
            "a stop closed connections whose requests were still running"
        );
    }
    open.shutdown().await;
}

/// Waits until the program stops; a sender that is gone means the same.
async fn stopped(stopping: &mut watch::Receiver<bool>) {
    let _ = stopping.wait_for(|stop| *stop).await;
}

/// The next client, taken only when there is a place for it.
async fn next(
    listener: &TcpListener,
    places: &Arc<Semaphore>,
) -> (TcpStream, OwnedSemaphorePermit) {
    loop {
        // The semaphore is never closed.
        let Ok(place) = Arc::clone(places).acquire_owned().await else {
            return std::future::pending().await;
        };
        match listener.accept().await {
            Ok((stream, _)) => return (stream, place),
            Err(e) => {
                tracing::warn!(cause = %Cause::new("accept: ").io_kind(e.kind()), "a connection was not accepted");
                drop(place);
                sleep(ACCEPT_PAUSE).await;
            }
        }
    }
}

async fn connection(
    stream: TcpStream,
    place: OwnedSemaphorePermit,
    router: Router,
    limits: Limits,
    mut stopping: watch::Receiver<bool>,
) {
    let _ = stream.set_nodelay(true);
    let io = SendLimit::new(TokioIo::new(stream), limits.answer);
    let serving = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.header)
        .max_buf_size(BUFFER)
        .serve_connection(io, TowerToHyperService::new(router));
    let mut serving = std::pin::pin!(serving);
    // An error here is the client's: gone, too slow, or not HTTP. The frame has logged what a request did.
    tokio::select! {
        _ = serving.as_mut() => {}
        () = stopped(&mut stopping) => {
            serving.as_mut().graceful_shutdown();
            let _ = serving.await;
        }
    }
    drop(place);
}
