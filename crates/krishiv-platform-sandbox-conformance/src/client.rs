// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The suite's side of the agent's channels: one request at a time, and a limit on every wait.

use std::collections::BTreeMap;
use std::time::Duration;

use krishiv_platform_sandbox_backend::{Endpoint, SandboxSpec};
use krishiv_sandbox_protocol::{
    Bytes, ChannelFrame, ControlReply, ControlRequest, Credential, DataReply, DataRequest, End,
    Exec, GetFile, IdentityFile, Open, OpenData, PutFile, PutIdentity, Refusal, Sensitive, VERSION,
    decode, encode,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::{Instant, sleep, timeout};

use crate::{Caller, ConformanceFailure, Harness, LIMIT, PAUSE, Stream, check, wrong};

/// The bytes of a file sent in one frame.
const CHUNK: usize = 32 * 1024;

/// One connection to the agent.
pub(crate) struct Connection {
    step: &'static str,
    stream: Box<dyn Stream>,
    read: Vec<u8>,
}

/// What a command did.
#[derive(Debug, Default)]
pub(crate) struct Ran {
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    /// How it ended; `None`: the agent refused it or ended it, as `refused` says.
    pub(crate) end: Option<End>,
    pub(crate) refused: Option<Refusal>,
}

impl Ran {
    pub(crate) fn out(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
}

impl Connection {
    /// Connects to `channel`, again until it works or [`LIMIT`] is over: the agent may still be starting.
    async fn connect<H: Harness>(
        h: &H,
        step: &'static str,
        channel: &Endpoint,
        caller: Caller,
    ) -> Result<Self, ConformanceFailure> {
        let until = Instant::now() + LIMIT;
        loop {
            match timeout(LIMIT, h.connect(channel, caller)).await {
                Ok(Ok(stream)) => {
                    return Ok(Self {
                        step,
                        stream,
                        read: Vec::new(),
                    });
                }
                Ok(Err(e)) if Instant::now() >= until => {
                    return Err(wrong(step, format!("the agent cannot be reached: {e}")));
                }
                Ok(Err(_)) => sleep(PAUSE).await,
                Err(_) => {
                    return Err(wrong(step, "connecting to the agent did not end in time"));
                }
            }
        }
    }

    async fn send<F: ChannelFrame>(&mut self, frame: &F) -> Result<(), ConformanceFailure> {
        let step = self.step;
        let bytes = encode(frame).map_err(|e| wrong(step, e.to_string()))?;
        let written = timeout(LIMIT, async {
            self.stream.write_all(&bytes).await?;
            self.stream.flush().await
        });
        match written.await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(e)) => Err(wrong(step, format!("a request could not be sent: {e}"))),
            Err(_) => Err(wrong(step, "a request was not taken in time")),
        }
    }

    /// The agent's next frame.
    async fn next<F: ChannelFrame>(&mut self) -> Result<F, ConformanceFailure> {
        let step = self.step;
        loop {
            if let Some((frame, len)) =
                decode(&self.read).map_err(|e| wrong(step, e.to_string()))?
            {
                self.read.drain(..len);
                return Ok(frame);
            }
            let mut buffer = [0; 8192];
            let n = match timeout(LIMIT, self.stream.read(&mut buffer)).await {
                Ok(Ok(0)) => return Err(wrong(step, "the agent closed the connection")),
                Ok(Ok(n)) => n,
                Ok(Err(e)) => return Err(wrong(step, format!("no answer: {e}"))),
                Err(_) => return Err(wrong(step, "no answer in time")),
            };
            self.read.extend(buffer.iter().take(n));
        }
    }

    /// One request on the control channel and its answer.
    pub(crate) async fn control(
        &mut self,
        request: ControlRequest,
    ) -> Result<ControlReply, ConformanceFailure> {
        self.send(&request).await?;
        self.next().await
    }

    /// One request on the control channel that the agent must take.
    pub(crate) async fn done(&mut self, request: ControlRequest) -> Result<(), ConformanceFailure> {
        let reply = self.control(request).await?;
        check(self.step, reply == ControlReply::Done, || {
            format!("the agent answered {reply:?}, not that it is done")
        })
    }
}

/// The agent of one sandbox, as `platformd` sees it.
pub(crate) struct Agent<'a, H: Harness> {
    h: &'a H,
    channel: &'a Endpoint,
    sandbox: String,
    bootstrap: String,
    /// Who may open the data channel: with `manager_files` the manager itself.
    files: Caller,
}

impl<'a, H: Harness> Agent<'a, H> {
    pub(crate) fn new(h: &'a H, channel: &'a Endpoint, spec: &SandboxSpec) -> Self {
        Self {
            h,
            channel,
            sandbox: spec.id.to_string(),
            bootstrap: spec.bootstrap.expose().to_owned(),
            files: if spec.manager_files {
                Caller::Control
            } else {
                Caller::Data
            },
        }
    }

    /// The credential the suite gives the agent for the connections after the first. Not a secret: it protects a
    /// sandbox that lives for one test.
    pub(crate) fn control_credential(&self) -> String {
        format!("conformance-control-{}", self.sandbox)
    }

    /// The first connection, with the credential that works once, and the identity that lets user code run.
    pub(crate) async fn claim(&self, step: &'static str) -> Result<Connection, ConformanceFailure> {
        let mut connection = self.opened(step, self.bootstrap()).await?;
        let identity = PutIdentity {
            files: vec![IdentityFile {
                name: "token"
                    .parse()
                    .map_err(|e| wrong(step, format!("the name of the token's file: {e}")))?,
                content: Sensitive::new("conformance-token"),
            }],
            remove: Vec::new(),
        };
        connection
            .done(ControlRequest::PutIdentity(identity))
            .await?;
        Ok(connection)
    }

    /// The credential of the first connection.
    pub(crate) fn bootstrap(&self) -> Credential {
        Credential::Bootstrap {
            bootstrap: Sensitive::new(self.bootstrap.clone()),
            control: Sensitive::new(self.control_credential()),
        }
    }

    /// A later control connection.
    pub(crate) async fn control(
        &self,
        step: &'static str,
    ) -> Result<Connection, ConformanceFailure> {
        let credential = Credential::Control(Sensitive::new(self.control_credential()));
        self.opened(step, credential).await
    }

    async fn opened(
        &self,
        step: &'static str,
        credential: Credential,
    ) -> Result<Connection, ConformanceFailure> {
        let (connection, reply) = self.open(step, credential).await?;
        check(step, matches!(reply, ControlReply::Opened(_)), || {
            format!("the agent answered the control channel's opening with {reply:?}")
        })?;
        Ok(connection)
    }

    /// A control connection and the agent's answer to `credential`.
    pub(crate) async fn open(
        &self,
        step: &'static str,
        credential: Credential,
    ) -> Result<(Connection, ControlReply), ConformanceFailure> {
        let mut connection =
            Connection::connect(self.h, step, self.channel, Caller::Control).await?;
        let reply = connection
            .control(ControlRequest::Open(Open {
                version: VERSION,
                sandbox: self.sandbox.clone(),
                credential,
            }))
            .await?;
        Ok((connection, reply))
    }

    /// A connection of the data channel with `request` sent on it.
    async fn data(
        &self,
        step: &'static str,
        request: DataRequest,
    ) -> Result<Connection, ConformanceFailure> {
        let mut connection = Connection::connect(self.h, step, self.channel, self.files).await?;
        // The manager proves itself on this channel too.
        let control = matches!(self.files, Caller::Control)
            .then(|| Sensitive::new(self.control_credential()));
        connection
            .send(&DataRequest::Open(OpenData {
                version: VERSION,
                sandbox: self.sandbox.clone(),
                control,
            }))
            .await?;
        let reply: DataReply = connection.next().await?;
        check(step, matches!(reply, DataReply::Opened(_)), || {
            format!("the agent answered the data channel's opening with {reply:?}")
        })?;
        connection.send(&request).await?;
        Ok(connection)
    }

    /// Runs `argv` in the sandbox.
    pub(crate) async fn exec(
        &self,
        step: &'static str,
        argv: &[&str],
        limit: Option<Duration>,
    ) -> Result<Ran, ConformanceFailure> {
        let request = DataRequest::Exec(Exec {
            argv: argv.iter().map(|&a| a.to_owned()).collect(),
            env: BTreeMap::new(),
            cwd: None,
            timeout_ms: limit.map(|l| u64::try_from(l.as_millis()).unwrap_or(u64::MAX)),
        });
        let mut connection = self.data(step, request).await?;
        let mut ran = Ran::default();
        loop {
            match connection.next().await? {
                DataReply::Stdout(Bytes(bytes)) => ran.stdout.extend(bytes),
                DataReply::Stderr(Bytes(bytes)) => ran.stderr.extend(bytes),
                DataReply::Exited(end) => ran.end = Some(end),
                DataReply::Refused(refusal) => ran.refused = Some(refusal),
                other => {
                    return Err(wrong(
                        step,
                        format!("the agent answered a command with {other:?}"),
                    ));
                }
            }
            if ran.end.is_some() || ran.refused.is_some() {
                return Ok(ran);
            }
        }
    }

    /// Runs the shell text `script` in the sandbox.
    pub(crate) async fn sh(
        &self,
        step: &'static str,
        script: &str,
    ) -> Result<Ran, ConformanceFailure> {
        self.exec(step, &["sh", "-c", script], None).await
    }

    /// The output of the shell text `script`, which must work.
    pub(crate) async fn output(
        &self,
        step: &'static str,
        script: &str,
    ) -> Result<String, ConformanceFailure> {
        let ran = self.sh(step, script).await?;
        check(step, ran.end == Some(End::Exited(0)), || {
            format!("`{script}` did not work: {ran:?}")
        })?;
        Ok(ran.out())
    }

    /// Writes a file and answers what the agent said.
    pub(crate) async fn put(
        &self,
        step: &'static str,
        path: &str,
        content: &[u8],
    ) -> Result<DataReply, ConformanceFailure> {
        let request = DataRequest::Put(PutFile {
            path: path.to_owned(),
            size: u64::try_from(content.len()).unwrap_or(u64::MAX),
            mode: 0o644,
        });
        let mut connection = self.data(step, request).await?;
        for chunk in content.chunks(CHUNK) {
            connection
                .send(&DataRequest::Chunk(Bytes(chunk.to_vec())))
                .await?;
        }
        connection.send(&DataRequest::End).await?;
        connection.next().await
    }

    /// Reads a file of at most `max_size` bytes: its content, or the refusal.
    pub(crate) async fn get(
        &self,
        step: &'static str,
        path: &str,
        max_size: u64,
    ) -> Result<Result<Vec<u8>, Refusal>, ConformanceFailure> {
        let request = DataRequest::Get(GetFile {
            path: path.to_owned(),
            max_size,
        });
        let mut connection = self.data(step, request).await?;
        let mut content = Vec::new();
        loop {
            match connection.next().await? {
                DataReply::Chunk(Bytes(bytes)) => content.extend(bytes),
                DataReply::Done => return Ok(Ok(content)),
                DataReply::Refused(refusal) => return Ok(Err(refusal)),
                other => {
                    return Err(wrong(
                        step,
                        format!("the agent answered a read with {other:?}"),
                    ));
                }
            }
        }
    }

    /// One request of the data channel with one answer.
    pub(crate) async fn ask(
        &self,
        step: &'static str,
        request: DataRequest,
    ) -> Result<DataReply, ConformanceFailure> {
        self.data(step, request).await?.next().await
    }
}
