// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The sandbox's server: a command that waits for work on one port of the loopback address, such as a notebook's
//! kernel.
//!
//! The data channel reaches it through [`connect`], one connection of the server on each connection of the channel. An
//! open one is neither work nor activity: a page that is only open must not keep a sandbox alive. Whether the server
//! works, it says itself, on the pipe that is its standard input ([`reports`]). It is user code, so its word is worth
//! no more than that: it can put off the idle stop, and never the deadline or a stop.

use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, DataReply, DataRequest, RefusalCode, SERVER_BUSY, SERVER_IDLE,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::unix::pipe;

use crate::agent::Agent;
use crate::channel::{Reader, Writer, refusal};
use crate::data::{Failed, PIECE};
use crate::listen::Incoming;

/// How long the server has to take a connection.
const CONNECT: Duration = Duration::from_secs(5);
/// How often a server that does not read is checked for a caller that left.
const CHECK: Duration = Duration::from_secs(1);
/// How often the server's reports are read, so that one that writes without end costs the agent little.
const REPORTS: Duration = Duration::from_millis(50);

/// Joins the caller with a new connection to the server, until the server closes its side or the caller is gone.
pub(crate) async fn connect(
    agent: &Arc<Agent>,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
) -> Result<(), Failed> {
    let (port, _place) = agent.server()?;
    let connected = TcpStream::connect((Ipv4Addr::LOCALHOST, port));
    let Ok(Ok(stream)) = tokio::time::timeout(CONNECT, connected).await else {
        return Err(refusal(RefusalCode::NotReady, "the server does not answer").into());
    };
    // Small messages both ways: none waits for the next one.
    let _ = stream.set_nodelay(true);
    writer.send(&DataReply::Connected).await?;
    let (from, to) = stream.into_split();
    tokio::select! {
        biased;
        sent = to_caller(from, writer) => sent,
        failed = to_server(reader, to) => Err(failed),
    }
}

/// Passes on what the server sends, to its end.
async fn to_caller(mut from: OwnedReadHalf, writer: &Writer) -> Result<(), Failed> {
    let mut buffer = vec![0; PIECE];
    loop {
        let n = match from.read(&mut buffer).await {
            Ok(0) => return Ok(writer.send(&DataReply::Done).await?),
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => {
                let why = "the server broke the connection off";
                return Err(refusal(RefusalCode::Internal, why).into());
            }
        };
        let bytes = buffer.get(..n).unwrap_or_default().to_vec();
        writer.send(&DataReply::Chunk(Bytes(bytes))).await?;
    }
}

/// Passes on what the caller sends. Ends only when the caller is gone or breaks the protocol: a server that reads no
/// more may still have something to say.
async fn to_server(reader: &mut Reader<Incoming>, to: OwnedWriteHalf) -> Failed {
    let mut to = Some(to);
    let mut ended = false;
    loop {
        match reader.next::<DataRequest>().await {
            Ok(DataRequest::Chunk(Bytes(bytes))) if !ended => {
                let Some(server) = &mut to else { continue };
                let written = {
                    let mut write = std::pin::pin!(server.write_all(&bytes));
                    loop {
                        tokio::select! {
                            written = &mut write => break written,
                            () = tokio::time::sleep(CHECK) => if reader.is_closed() {
                                return Failed::Gone;
                            },
                        }
                    }
                };
                if written.is_err() {
                    to = None;
                }
            }
            Ok(DataRequest::End) if !ended => {
                ended = true;
                // Dropping this half closes the sending side.
                to = None;
            }
            Ok(_) => {
                let why = "only bytes for the server may follow a connect";
                return refusal(RefusalCode::Invalid, why).into();
            }
            Err(e) => return e.into(),
        }
    }
}

/// Takes the server's reports from its pipe until nobody can write there any more.
pub(crate) async fn reports(agent: Arc<Agent>, from: pipe::Receiver) {
    let mut buffer = [0; 1024];
    loop {
        if from.readable().await.is_err() {
            break;
        }
        match from.try_read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(busy) = last_report(buffer.get(..n).unwrap_or_default()) {
                    agent.reported(busy);
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                continue;
            }
            Err(_) => break,
        }
        tokio::time::sleep(REPORTS).await;
    }
    agent.reports_no_more();
}

/// What the last report in `bytes` says. Any other byte says nothing.
fn last_report(bytes: &[u8]) -> Option<bool> {
    bytes.iter().rev().find_map(|byte| match *byte {
        SERVER_BUSY => Some(true),
        SERVER_IDLE => Some(false),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_report_counts() {
        assert_eq!(last_report(b"1"), Some(true));
        assert_eq!(last_report(b"110"), Some(false));
        assert_eq!(last_report(b"01\n"), Some(true));
        assert_eq!(last_report(b"x\n"), None);
        assert_eq!(last_report(b""), None);
    }
}
