// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The control channel: what the sandbox manager asks, one answer to each request, in order.
//!
//! It carries no content of the sandbox but the values a task leaves behind. Whoever holds the sandbox's control
//! credential may use it; the first frame proves that.

use std::sync::Arc;
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, Opened, Refusal, RefusalCode, Stop,
};
use tokio::net::unix::OwnedReadHalf;
use tokio::sync::OwnedSemaphorePermit;

use crate::agent::{Agent, FIRST_FRAME, LAST_FRAMES};
use crate::channel::{ChannelError, Reader, Writer, refusal};

/// Answers one connection until it closes or breaks the protocol.
pub(crate) async fn serve(
    agent: &Arc<Agent>,
    reader: &mut Reader<OwnedReadHalf>,
    writer: Writer,
    opening: OwnedSemaphorePermit,
) {
    let opened = match tokio::time::timeout(FIRST_FRAME, reader.next()).await {
        Ok(Ok(ControlRequest::Open(open))) => agent.admit(&open),
        Ok(Ok(_)) => Err(refusal(
            RefusalCode::NotAllowed,
            "the connection is not open",
        )),
        Ok(Err(e)) => match e.refusal() {
            Some(r) => Err(r),
            None => return,
        },
        Err(_) => return,
    };
    match opened {
        Ok(version) => {
            let reply = ControlReply::Opened(Opened { version });
            if writer.send(&reply).await.is_err() {
                return;
            }
        }
        Err(r) => {
            let _ = writer.send(&ControlReply::Refused(r)).await;
            return;
        }
    }
    drop(opening);
    loop {
        let request = match reader.next::<ControlRequest>().await {
            Ok(request) => request,
            Err(e) => {
                if let Some(r) = e.refusal() {
                    let _ = writer.send(&ControlReply::Refused(r)).await;
                }
                return;
            }
        };
        let (reply, last) = match request {
            ControlRequest::Open(_) => (
                Err(refusal(
                    RefusalCode::Invalid,
                    "the connection is already open",
                )),
                true,
            ),
            ControlRequest::PutIdentity(put) => {
                // In a task of its own: a connection that closes must not leave half of the files replaced.
                let agent = Arc::clone(agent);
                let put = tokio::spawn(async move { agent.put_identity(put).await });
                let done = put.await.unwrap_or_else(|_| {
                    Err(refusal(
                        RefusalCode::Internal,
                        "the identity was not written",
                    ))
                });
                (done.map(|()| ControlReply::Done), false)
            }
            ControlRequest::SetDeadline(to) => {
                agent.set_deadline(to.at_ms);
                (Ok(ControlReply::Done), false)
            }
            ControlRequest::Status => (Ok(ControlReply::Status(agent.status())), false),
            ControlRequest::Values => (
                agent.values().map(|v| ControlReply::Values(Bytes(v))),
                false,
            ),
            ControlRequest::Stop(stop) => {
                if stop_and_answer(agent, &writer, stop).await.is_err() {
                    return;
                }
                continue;
            }
        };
        let reply = reply.unwrap_or_else(|r: Refusal| ControlReply::Refused(r));
        if writer.send(&reply).await.is_err() || last {
            return;
        }
    }
}

/// Stops the sandbox and answers with its last state. The stop goes on when the connection closes, and the agent
/// exits only once the answer had its time to be written.
async fn stop_and_answer(
    agent: &Arc<Agent>,
    writer: &Writer,
    stop: Stop,
) -> Result<(), ChannelError> {
    let pending = agent.pending_stop();
    let (agent, writer) = (Arc::clone(agent), writer.clone());
    let task = tokio::spawn(async move {
        agent
            .stop(Duration::from_millis(stop.grace_ms.into()))
            .await;
        let reply = ControlReply::Status(agent.status());
        let sent = tokio::time::timeout(LAST_FRAMES, async {
            writer.send(&reply).await?;
            writer.flushed().await
        });
        let sent = sent.await.unwrap_or(Err(ChannelError::Closed));
        drop(pending);
        sent
    });
    task.await.unwrap_or(Err(ChannelError::Closed))
}
