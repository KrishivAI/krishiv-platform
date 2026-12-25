// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The manager's side of an agent's control channel: a Unix socket, or TCP with TLS 1.3 and a certificate on both sides.
//!
//! Over TCP nothing is sent before the listener has shown the key that is derived for this sandbox. What an agent
//! answers is not trusted: a message of its own is left out of every error, and one answer is read per request.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::Endpoint;
use krishiv_platform_types::SandboxId;
use krishiv_sandbox_protocol::{
    ControlReply, ControlRequest, Credential, Open, PutIdentity, RefusalCode, SetDeadline, Status,
    Stop, VERSION, decode, encode,
};
use rustls::ClientConfig;
use rustls::client::{ResolvesClientCert, Resumption};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpStream, UnixStream};
use tokio_rustls::TlsConnector;

use crate::credential::ControlKey;
use crate::seams::{Agent, AgentError, Agents, SeamFuture};

/// Opens the control channels of real agents.
pub struct ControlChannels {
    key: ControlKey,
    caller: Option<Arc<dyn ResolvesClientCert>>,
}

impl ControlChannels {
    /// `key` derives the key each agent must show. `caller` has the certificate this copy of `platformd` shows to agents
    /// over TCP and is asked again at each connection; without one only Unix sockets are used.
    #[must_use]
    pub fn new(key: ControlKey, caller: Option<Arc<dyn ResolvesClientCert>>) -> Self {
        Self { key, caller }
    }

    async fn open(
        &self,
        channel: &Endpoint,
        sandbox: SandboxId,
    ) -> Result<Box<dyn Stream>, AgentError> {
        match channel {
            Endpoint::Unix(path) => Ok(Box::new(
                UnixStream::connect(path).await.map_err(unreached)?,
            )),
            Endpoint::Tcp(address) => {
                let config = self.tls(sandbox)?;
                let tcp = TcpStream::connect(address).await.map_err(unreached)?;
                tcp.set_nodelay(true).map_err(unreached)?;
                // Nobody reads the name: the key says which agent it is.
                let name = ServerName::IpAddress(address.ip().into());
                let tls = TlsConnector::from(Arc::new(config))
                    .connect(name, tcp)
                    .await
                    .map_err(unreached)?;
                Ok(Box::new(tls))
            }
        }
    }

    fn tls(&self, sandbox: SandboxId) -> Result<ClientConfig, AgentError> {
        let caller = self
            .caller
            .as_ref()
            .ok_or_else(|| unavailable("there is no certificate to show it"))?;
        let key = self
            .key
            .agent_key(sandbox)
            .map_err(|_| unavailable("the key it must show could not be derived"))?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| unavailable("TLS 1.3 is not there"))?
            .dangerous()
            .with_custom_certificate_verifier(key.verifier())
            .with_client_cert_resolver(Arc::clone(caller));
        // Both sides show their keys at every connection.
        config.resumption = Resumption::disabled();
        Ok(config)
    }
}

impl fmt::Debug for ControlChannels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ControlChannels").finish_non_exhaustive()
    }
}

impl Agents for ControlChannels {
    fn connect<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        credential: Credential,
    ) -> SeamFuture<'a, Box<dyn Agent>, AgentError> {
        Box::pin(async move {
            let mut control = Control {
                stream: self.open(channel, sandbox).await?,
                read: Vec::new(),
                waiting: false,
            };
            let open = Open {
                version: VERSION,
                sandbox: sandbox.to_string(),
                credential,
            };
            match control.ask(&ControlRequest::Open(open)).await? {
                ControlReply::Opened(opened) if opened.version == VERSION => {
                    Ok(Box::new(control) as Box<dyn Agent>)
                }
                ControlReply::Opened(_) => Err(unavailable("it speaks another version")),
                other => Err(unexpected(&other)),
            }
        })
    }
}

trait Stream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> Stream for T {}

/// An open channel.
struct Control {
    stream: Box<dyn Stream>,
    /// What was read and is not yet a whole frame: at most one frame and one read.
    read: Vec<u8>,
    /// A request has no answer yet. A caller that gave up on one cannot ask again, or it would take the answer to the
    /// first request for the answer to the second.
    waiting: bool,
}

impl Control {
    async fn ask(&mut self, request: &ControlRequest) -> Result<ControlReply, AgentError> {
        if self.waiting || !self.read.is_empty() {
            return Err(unavailable("the channel is out of step"));
        }
        let bytes = encode(request).map_err(|_| unavailable("the request is too large"))?;
        self.waiting = true;
        self.stream.write_all(&bytes).await.map_err(unreached)?;
        self.stream.flush().await.map_err(unreached)?;
        let reply = self.next().await?;
        self.waiting = false;
        Ok(reply)
    }

    async fn next(&mut self) -> Result<ControlReply, AgentError> {
        let mut buffer = [0; 8192];
        loop {
            // The reason can quote what the agent sent, so it is not passed on.
            let frame = decode(&self.read).map_err(|_| unavailable("its answer is no frame"))?;
            if let Some((reply, len)) = frame {
                self.read.drain(..len);
                return Ok(reply);
            }
            let n = self.stream.read(&mut buffer).await.map_err(unreached)?;
            if n == 0 {
                return Err(unavailable("it closed the connection"));
            }
            self.read.extend(buffer.iter().take(n));
        }
    }

    async fn done(&mut self, request: ControlRequest) -> Result<(), AgentError> {
        match self.ask(&request).await? {
            ControlReply::Done => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    async fn state(&mut self, request: ControlRequest) -> Result<Status, AgentError> {
        match self.ask(&request).await? {
            ControlReply::Status(status) => Ok(status),
            other => Err(unexpected(&other)),
        }
    }
}

impl Agent for Control {
    fn put_identity(&mut self, files: PutIdentity) -> SeamFuture<'_, (), AgentError> {
        Box::pin(self.done(ControlRequest::PutIdentity(files)))
    }

    fn set_deadline(&mut self, at: Timestamp) -> SeamFuture<'_, (), AgentError> {
        let at_ms = at.as_millisecond();
        Box::pin(self.done(ControlRequest::SetDeadline(SetDeadline { at_ms })))
    }

    fn status(&mut self) -> SeamFuture<'_, Status, AgentError> {
        Box::pin(self.state(ControlRequest::Status))
    }

    fn stop(&mut self, grace: Duration) -> SeamFuture<'_, Status, AgentError> {
        let grace_ms = u32::try_from(grace.as_millis()).unwrap_or(u32::MAX);
        Box::pin(self.state(ControlRequest::Stop(Stop { grace_ms })))
    }
}

fn unavailable(why: &str) -> AgentError {
    AgentError::Unavailable(why.to_owned())
}

#[expect(clippy::needless_pass_by_value, reason = "it is what `map_err` takes")]
fn unreached(e: std::io::Error) -> AgentError {
    AgentError::Unavailable(e.to_string())
}

/// An answer other than the one to the request.
fn unexpected(reply: &ControlReply) -> AgentError {
    match reply {
        ControlReply::Refused(refusal) if refusal.code == RefusalCode::NotAllowed => {
            AgentError::NotAllowed
        }
        ControlReply::Refused(refusal) => {
            AgentError::Unavailable(format!("it refused: {:?}", refusal.code))
        }
        _ => unavailable("its answer is to another request"),
    }
}

#[cfg(test)]
mod tests {
    mod cases;
}
