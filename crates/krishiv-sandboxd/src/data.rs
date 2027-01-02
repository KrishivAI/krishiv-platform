// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The data channel: one command, one file operation or one connection to the sandbox's server on each connection.
//!
//! A command gets what the caller sends as its standard input and its output goes back as it comes. The caller must
//! keep its side of the connection open until it has the answer: a connection that closes, also only in the sending
//! direction, ends the command. What a command writes after its own end, through a process it left behind, is sent as
//! far as it is there at the end, and no more: the answer does not wait for such a process.
//!
//! The command ends with its process group. A process that left the group and whose parent ended lives until the
//! sandbox's stop or deadline.

use std::collections::VecDeque;
use std::future::pending;
use std::io::ErrorKind;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, DataReply, DataRequest, Exec, Opened, Refusal, RefusalCode, check_argv, check_env,
};
use tokio::net::unix::pipe;
use tokio::sync::OwnedSemaphorePermit;

use crate::agent::{Agent, FIRST_FRAME};
use crate::channel::{ChannelError, Reader, Writer, refusal};
use crate::listen::{Access, Incoming};
use crate::{files, server};

/// How long an open connection has to say what it wants.
const REQUEST: Duration = Duration::from_secs(60);
/// How long the other side has to take one piece of the output once the command has ended.
const TAKEN: Duration = Duration::from_secs(60);
/// How long a killed command has to be collected.
const COLLECTED: Duration = Duration::from_secs(10);
/// How often a command that does not read its input is checked for a caller that left.
const CHECK: Duration = Duration::from_secs(1);
/// Pieces of input that wait for the command, at most.
const QUEUE: usize = 4;
/// What one frame carries.
pub(crate) const PIECE: usize = 64 * 1024;
/// What is read from each output after the end, at most: more than a pipe holds.
const LEFT_OVER: usize = 1024 * 1024;

/// Why an operation ended without its answer.
#[derive(Debug)]
pub(crate) enum Failed {
    Refused(Refusal),
    /// The caller is gone; nobody reads an answer.
    Gone,
}

impl From<Refusal> for Failed {
    fn from(r: Refusal) -> Self {
        Self::Refused(r)
    }
}

impl From<ChannelError> for Failed {
    fn from(e: ChannelError) -> Self {
        e.refusal().map_or(Self::Gone, Self::Refused)
    }
}

/// Answers one connection of a caller with `access`.
pub(crate) async fn serve(
    agent: &Arc<Agent>,
    reader: &mut Reader<Incoming>,
    writer: Writer,
    opening: OwnedSemaphorePermit,
    access: Access,
) {
    let refused = match operation(agent, reader, &writer, opening, access).await {
        Ok(()) | Err(Failed::Gone) => return,
        Err(Failed::Refused(r)) => r,
    };
    let _ = writer.send(&DataReply::Refused(refused)).await;
}

async fn operation(
    agent: &Arc<Agent>,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
    opening: OwnedSemaphorePermit,
    access: Access,
) -> Result<(), Failed> {
    let open = tokio::time::timeout(FIRST_FRAME, reader.next()).await;
    let (version, manager) = match open.map_err(|_| Failed::Gone)?? {
        // The credential alone makes nobody the manager: they may use the control channel too.
        DataRequest::Open(open) => (
            agent.admit_data(&open, access)?,
            access.control && open.control.is_some(),
        ),
        _ => {
            return Err(refusal(RefusalCode::NotAllowed, "the connection is not open").into());
        }
    };
    writer.send(&DataReply::Opened(Opened { version })).await?;
    drop(opening);
    let request = tokio::time::timeout(REQUEST, reader.next()).await;
    let request = request
        .map_err(|_| refusal(RefusalCode::Timeout, "no operation was asked for in time"))??;
    if manager && !moves_home_file(&request) {
        let why = "the manager only moves files of the sandbox's home";
        return Err(refusal(RefusalCode::NotAllowed, why).into());
    }
    // A task's files have to be there before its command starts, and the identity starts it: the manager puts them into
    // the home. A session's ingress waits for the identity.
    let early = manager && matches!(&request, DataRequest::Put(_));
    if request == DataRequest::Connect {
        return server::connect(agent, reader, writer).await;
    }
    // Counts as activity until this function returns.
    let _operation = agent.begin(early)?;
    match request {
        DataRequest::Exec(exec) => run(agent, reader, writer, exec).await,
        DataRequest::Put(put) => files::put(agent, reader, writer, put).await,
        DataRequest::Get(get) => files::get(agent, reader, writer, get).await,
        DataRequest::List(list) => files::list(agent, reader, writer, list).await,
        DataRequest::Open(_) | DataRequest::Chunk(_) | DataRequest::End | DataRequest::Connect => {
            Err(refusal(RefusalCode::Invalid, "an operation must come first").into())
        }
    }
}

/// Whether `request` is what the manager may ask: one file of the home, in or out. The way to it follows no link, so the
/// identity is not in reach.
fn moves_home_file(request: &DataRequest) -> bool {
    let path = match request {
        DataRequest::Put(put) => &put.path,
        DataRequest::Get(get) => &get.path,
        _ => return false,
    };
    !path.starts_with('/')
}

async fn run(
    agent: &Arc<Agent>,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
    exec: Exec,
) -> Result<(), Failed> {
    let invalid = |e: String| refusal(RefusalCode::Invalid, e);
    check_argv("argv", &exec.argv).map_err(|e| invalid(e.to_string()))?;
    check_env("env", &exec.env).map_err(|e| invalid(e.to_string()))?;
    let cwd = exec.cwd.as_deref().map(files::absolute).transpose()?;
    let mut command = agent.user_command(&exec.argv, &exec.env, cwd.map(Path::new))?;
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let before = agent.memory_kills();
    let (mut child, mut running) = agent.spawn(&mut command)?;
    let mut input = Input::new(child.stdin.take().map(OwnedFd::from))?;
    let stdout = receiver(child.stdout.take().map(OwnedFd::from))?;
    let stderr = receiver(child.stderr.take().map(OwnedFd::from))?;

    let timeout = async {
        match exec.timeout_ms {
            Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
            None => pending().await,
        }
    };
    // `None` is the timeout. Returning early drops `running`, which kills the command.
    let ended = tokio::select! {
        biased;
        ended = running.ended() => Some(ended),
        () = timeout => None,
        failed = input.feed(reader) => return Err(failed),
        failed = pump(&stdout, writer, DataReply::Stdout) => return Err(failed),
        failed = pump(&stderr, writer, DataReply::Stderr) => return Err(failed),
    };
    let timed_out = ended.is_none();
    let status = match ended {
        Some(status) => status,
        None => {
            running.kill();
            tokio::time::timeout(COLLECTED, running.ended())
                .await
                .map_err(|_| refusal(RefusalCode::Internal, "the command cannot be ended"))?
        }
    };
    left_over(&stdout, writer, DataReply::Stdout).await?;
    left_over(&stderr, writer, DataReply::Stderr).await?;
    if timed_out {
        return Err(refusal(
            RefusalCode::Timeout,
            "the command took too long and was ended",
        )
        .into());
    }
    let status =
        status.map_err(|_| refusal(RefusalCode::Internal, "the command's end was not seen"))?;
    let end = agent.end(status, before);
    Ok(writer.send(&DataReply::Exited(end)).await?)
}

pub(crate) fn receiver(fd: Option<OwnedFd>) -> Result<pipe::Receiver, Refusal> {
    let pipe = fd.and_then(|fd| pipe::Receiver::from_owned_fd(fd).ok());
    pipe.ok_or_else(|| refusal(RefusalCode::Internal, "a pipe cannot be used"))
}

pub(crate) fn sender(fd: Option<OwnedFd>) -> Result<pipe::Sender, Refusal> {
    let pipe = fd.and_then(|fd| pipe::Sender::from_owned_fd(fd).ok());
    pipe.ok_or_else(|| refusal(RefusalCode::Internal, "a pipe cannot be used"))
}

/// Sends one output as it comes. Ends only when the caller is gone; after the output's end it waits for ever. Being
/// dropped loses nothing, since bytes leave the pipe only when there is room for their frame.
async fn pump(from: &pipe::Receiver, writer: &Writer, frame: fn(Bytes) -> DataReply) -> Failed {
    let mut buffer = vec![0; PIECE];
    loop {
        if from.readable().await.is_err() {
            return pending().await;
        }
        let room = match writer.room().await {
            Ok(room) => room,
            Err(e) => return e.into(),
        };
        match from.try_read(&mut buffer) {
            Ok(0) => {
                drop(room);
                return pending().await;
            }
            Ok(n) => {
                let bytes = buffer.get(..n).unwrap_or_default().to_vec();
                if let Err(e) = room.send(&frame(Bytes(bytes))) {
                    return e.into();
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) => {
                drop(room);
                return pending().await;
            }
        }
    }
}

/// Sends what a pipe still holds after the command's end. It reads the pipe itself: the runtime may not have heard
/// yet of the last bytes.
async fn left_over(
    from: &pipe::Receiver,
    writer: &Writer,
    frame: fn(Bytes) -> DataReply,
) -> Result<(), Failed> {
    let mut buffer = vec![0; PIECE];
    let mut sent = 0;
    while sent < LEFT_OVER {
        let n = match rustix::io::read(from, &mut buffer) {
            Ok(0) | Err(rustix::io::Errno::AGAIN) => break,
            Ok(n) => n,
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
        };
        let bytes = buffer.get(..n).unwrap_or_default().to_vec();
        let reply = frame(Bytes(bytes));
        let taken = tokio::time::timeout(TAKEN, writer.send(&reply)).await;
        taken.map_err(|_| Failed::Gone)??;
        sent += n;
    }
    Ok(())
}

/// The command's standard input, and what waits for it.
struct Input {
    /// `None` once it was closed, by the caller's `End` or by the command.
    pipe: Option<pipe::Sender>,
    queue: VecDeque<Vec<u8>>,
    /// How much of the queue's first piece was written.
    written: usize,
    ended: bool,
}

impl Input {
    fn new(fd: Option<OwnedFd>) -> Result<Self, Refusal> {
        Ok(Self {
            pipe: Some(sender(fd)?),
            queue: VecDeque::new(),
            written: 0,
            ended: false,
        })
    }

    /// Passes the caller's pieces on. Ends only when the caller is gone or breaks the protocol.
    async fn feed(&mut self, reader: &mut Reader<Incoming>) -> Failed {
        loop {
            if self.ended && self.queue.is_empty() {
                self.pipe = None;
            }
            let full = self.queue.len() >= QUEUE;
            let waits = !self.queue.is_empty();
            tokio::select! {
                frame = reader.next::<DataRequest>(), if !full => match frame {
                    Ok(DataRequest::Chunk(Bytes(bytes))) if !self.ended => {
                        // A command that closed its input does not hear of more; that is no error.
                        if self.pipe.is_some() && !bytes.is_empty() {
                            self.queue.push_back(bytes);
                        }
                    }
                    Ok(DataRequest::End) if !self.ended => self.ended = true,
                    Ok(_) => {
                        return refusal(RefusalCode::Invalid, "only input may follow a command").into();
                    }
                    Err(e) => return e.into(),
                },
                () = writable(self.pipe.as_ref()), if waits => self.write(),
                () = tokio::time::sleep(CHECK), if full => {
                    if reader.is_closed() {
                        return Failed::Gone;
                    }
                }
            }
        }
    }

    fn write(&mut self) {
        let (Some(pipe), Some(first)) = (&self.pipe, self.queue.front()) else {
            return;
        };
        match pipe.try_write(first.get(self.written..).unwrap_or_default()) {
            Ok(n) => {
                self.written += n;
                if self.written >= first.len() {
                    self.queue.pop_front();
                    self.written = 0;
                }
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) => {
                self.pipe = None;
                self.queue.clear();
                self.written = 0;
            }
        }
    }
}

async fn writable(pipe: Option<&pipe::Sender>) {
    match pipe {
        // An error shows at the next write.
        Some(pipe) => drop(pipe.writable().await),
        None => pending().await,
    }
}
