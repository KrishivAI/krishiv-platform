// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The manager's side of an agent's channels: a Unix socket, or TCP with TLS 1.3 and a certificate on both sides.
//!
//! Over TCP nothing is sent before the listener has shown the key that is derived for this sandbox. What an agent
//! answers is not trusted: a message of its own is left out of every error, and one answer is read per request.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_api::sandboxes::HomePath;
use krishiv_platform_sandbox_backend::Endpoint;
use krishiv_platform_types::SandboxId;
use krishiv_sandbox_protocol::{
    Bytes, ChannelFrame, ControlReply, ControlRequest, Credential, DataReply, DataRequest, GetFile,
    Open, OpenData, PutFile, PutIdentity, RefusalCode, SetDeadline, Status, Stop, VERSION, decode,
    encode,
};
use rustls::ClientConfig;
use rustls::client::{ResolvesClientCert, Resumption};
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpStream, UnixStream};
use tokio_rustls::TlsConnector;

use crate::credential::ControlKey;
use crate::seams::{Agent, AgentError, Agents, SeamFuture};

/// How much of a file goes in one frame.
const PIECE: usize = 64 * 1024;

/// The permission bits of a file that is put in: the code may read and change it.
const MODE: u32 = 0o644;

/// Opens the channels of real agents.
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

impl ControlChannels {
    /// Opens a data channel, with the credential the first control connection set: an agent takes the manager's
    /// certificate for no data without it.
    async fn data(&self, channel: &Endpoint, sandbox: SandboxId) -> Result<Data, AgentError> {
        let mut data = Data {
            stream: self.open(channel, sandbox).await?,
            read: Vec::new(),
        };
        let open = OpenData {
            version: VERSION,
            sandbox: sandbox.to_string(),
            control: Some(self.key.credential(sandbox)),
        };
        data.send(&DataRequest::Open(open)).await?;
        match data.next().await? {
            DataReply::Opened(opened) if opened.version == VERSION => Ok(data),
            DataReply::Opened(_) => Err(unavailable("it speaks another version")),
            other => Err(not_data(&other)),
        }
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

    fn put_file<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        path: &'a HomePath,
        content: &'a [u8],
    ) -> SeamFuture<'a, (), AgentError> {
        Box::pin(async move { self.data(channel, sandbox).await?.put(path, content).await })
    }

    fn get_file<'a>(
        &'a self,
        channel: &'a Endpoint,
        sandbox: SandboxId,
        path: &'a HomePath,
        max_size: u64,
    ) -> SeamFuture<'a, Option<Vec<u8>>, AgentError> {
        Box::pin(async move { self.data(channel, sandbox).await?.get(path, max_size).await })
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
        let reply = frame(&mut *self.stream, &mut self.read).await?;
        self.waiting = false;
        Ok(reply)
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

/// An open data channel, good for one operation.
struct Data {
    stream: Box<dyn Stream>,
    /// As in [`Control`].
    read: Vec<u8>,
}

impl Data {
    async fn send(&mut self, request: &DataRequest) -> Result<(), AgentError> {
        let bytes = encode(request).map_err(|_| unavailable("the request is too large"))?;
        self.stream.write_all(&bytes).await.map_err(unreached)?;
        self.stream.flush().await.map_err(unreached)
    }

    async fn next(&mut self) -> Result<DataReply, AgentError> {
        frame(&mut *self.stream, &mut self.read).await
    }

    async fn put(&mut self, path: &HomePath, content: &[u8]) -> Result<(), AgentError> {
        let sent = self.send_file(path, content).await;
        // An agent that refuses the file does so before it has all of it, and closes. Its answer says more than the
        // failed write.
        match (self.next().await, sent) {
            (Ok(DataReply::Done), Ok(())) => Ok(()),
            (Ok(other), _) => Err(not_data(&other)),
            (Err(_), Err(e)) | (Err(e), Ok(())) => Err(e),
        }
    }

    async fn send_file(&mut self, path: &HomePath, content: &[u8]) -> Result<(), AgentError> {
        self.send(&DataRequest::Put(PutFile {
            path: path.as_str().to_owned(),
            size: u64::try_from(content.len()).unwrap_or(u64::MAX),
            mode: MODE,
        }))
        .await?;
        for piece in content.chunks(PIECE) {
            self.send(&DataRequest::Chunk(Bytes(piece.to_vec())))
                .await?;
        }
        self.send(&DataRequest::End).await
    }

    async fn get(&mut self, path: &HomePath, max_size: u64) -> Result<Option<Vec<u8>>, AgentError> {
        self.send(&DataRequest::Get(GetFile {
            path: path.as_str().to_owned(),
            max_size,
        }))
        .await?;
        let max = usize::try_from(max_size).unwrap_or(usize::MAX);
        let mut content = Vec::new();
        loop {
            match self.next().await? {
                DataReply::Chunk(Bytes(piece)) => {
                    // The agent is not trusted to keep to the size.
                    if piece.len() > max.saturating_sub(content.len()) {
                        return Err(unavailable("it sends more than was asked for"));
                    }
                    content.extend(piece);
                }
                DataReply::Done => return Ok(Some(content)),
                DataReply::Refused(refusal) if refusal.code == RefusalCode::NotFound => {
                    return Ok(None);
                }
                other => return Err(not_data(&other)),
            }
        }
    }
}

/// Reads the next frame. `read` holds what came after the last one.
async fn frame<F: ChannelFrame>(
    stream: &mut dyn Stream,
    read: &mut Vec<u8>,
) -> Result<F, AgentError> {
    let mut buffer = [0; 8192];
    loop {
        // The reason can quote what the agent sent, so it is not passed on.
        let frame = decode(read).map_err(|_| unavailable("its answer is no frame"))?;
        if let Some((frame, len)) = frame {
            read.drain(..len);
            return Ok(frame);
        }
        let n = stream.read(&mut buffer).await.map_err(unreached)?;
        if n == 0 {
            return Err(unavailable("it closed the connection"));
        }
        read.extend(buffer.iter().take(n));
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

/// An answer on the data channel that is no success. There is no credential to refuse there, so a refusal is never
/// [`AgentError::NotAllowed`].
fn not_data(reply: &DataReply) -> AgentError {
    match reply {
        DataReply::Refused(refusal) => {
            AgentError::Unavailable(format!("it refused: {:?}", refusal.code))
        }
        _ => unavailable("its answer is to another request"),
    }
}

#[cfg(test)]
mod tests {
    mod cases;
}
