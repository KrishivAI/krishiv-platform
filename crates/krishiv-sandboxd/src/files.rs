// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! File operations, through a helper process.
//!
//! The agent never opens a path of the sandbox's tree itself: user code chooses what is behind it, and a link, a pipe
//! or a slow file system would act with the agent's rights or hold it up. A small program
//! (`krishiv-sandbox-files`, see [`crate::helper`]) does it instead, as the sandbox's user and behind the same limits
//! as user code, and speaks the channels' frames on its standard input and output.

use std::ffi::OsStr;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use krishiv_sandbox_protocol::{
    Bytes, ChannelFrame, ControlReply, ControlRequest, DataReply, DataRequest, GetFile, ListFiles,
    MAX_VALUES, PutFile, PutIdentity, Refusal, RefusalCode, SandboxLimits,
};
use tokio::io::AsyncWriteExt as _;
use tokio::net::unix::pipe;

use crate::agent::Agent;
use crate::channel::{ChannelError, Reader, Writer, refusal};
use crate::data::{Failed, receiver, sender};
use crate::listen::Incoming;
use crate::processes::Running;

/// What a helper does. One that reads is started after the deadline, too (see [`crate::deadline`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    Read,
    Other,
}

/// How long one step may take, of the helper or of the caller.
const STEP: Duration = Duration::from_secs(60);
/// How long a helper has to tidy up after an operation that was given up.
const TIDY: Duration = Duration::from_secs(2);

/// A path that a caller named: absolute, and one that the system can take.
pub(crate) fn absolute(path: &str) -> Result<&str, Refusal> {
    if !path.starts_with('/') || path.contains('\0') {
        return Err(refusal(
            RefusalCode::Invalid,
            "a path must be absolute and hold no NUL",
        ));
    }
    Ok(path)
}

/// The folder that the helper of a put or a get starts in: the sandbox's home for a relative path, which is how a caller
/// names a file without knowing where the backend put the home. Such a path only goes down, and the helper follows no
/// link on it.
fn folder<'a>(agent: &'a Agent, path: &str) -> Result<&'a Path, Refusal> {
    if path.starts_with('/') {
        return absolute(path).map(|_| Path::new("/"));
    }
    if path.contains('\0') || path.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(refusal(
            RefusalCode::Invalid,
            "a path in the home must name a file below it",
        ));
    }
    Ok(&agent.config().home)
}

fn took_too_long() -> Refusal {
    refusal(RefusalCode::Timeout, "a file operation took too long")
}

fn lost() -> Refusal {
    refusal(
        RefusalCode::HelperLost,
        "the file helper ended before it answered",
    )
}

fn unexpected() -> Refusal {
    refusal(
        RefusalCode::Internal,
        "the file helper answered something else",
    )
}

async fn step<T>(f: impl Future<Output = T>) -> Result<T, Refusal> {
    tokio::time::timeout(STEP, f)
        .await
        .map_err(|_| took_too_long())
}

/// One helper process. Dropping it kills it.
struct Helper {
    running: Running,
    stdin: Option<pipe::Sender>,
    out: Reader<pipe::Receiver>,
}

impl Helper {
    fn start(
        agent: &Agent,
        args: &[&OsStr],
        mut limits: SandboxLimits,
        cwd: &Path,
        what: Use,
    ) -> Result<Self, Refusal> {
        let program = &agent.config().helper;
        limits.read.push(program.clone());
        limits.inet = false;
        let mut argv = vec![program.as_os_str()];
        argv.extend(args);
        let mut command = agent.confined(&argv, limits, cwd)?;
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let (mut child, running) = agent.spawn(&mut command, what == Use::Read)?;
        Ok(Self {
            running,
            stdin: Some(sender(child.stdin.take().map(OwnedFd::from))?),
            out: Reader::new(receiver(child.stdout.take().map(OwnedFd::from))?),
        })
    }

    /// For one file at `path`, as a caller named it. One in the home needs no identity file, so its helper reads none.
    fn file(agent: &Agent, path: &str, what: Use) -> Result<Self, Refusal> {
        let cwd = folder(agent, path)?;
        if path.starts_with('/') {
            Self::files(agent, cwd, what)
        } else {
            Self::start(agent, &[], agent.config().limits.clone(), cwd, what)
        }
    }

    /// For the files of the sandbox: the same limits as user code has.
    fn files(agent: &Agent, cwd: &Path, what: Use) -> Result<Self, Refusal> {
        let mut limits = agent.config().limits.clone();
        limits.read.push(agent.config().identity_dir.clone());
        Self::start(agent, &[], limits, cwd, what)
    }

    /// Sends one frame. `false`: the helper takes no more, and its answer says why.
    async fn send<F: ChannelFrame>(&mut self, frame: &F) -> Result<bool, Refusal> {
        let bytes = krishiv_sandbox_protocol::encode(frame)
            .map_err(|e| refusal(RefusalCode::Invalid, e.to_string()))?;
        let Some(stdin) = &mut self.stdin else {
            return Ok(false);
        };
        Ok(step(stdin.write_all(&bytes)).await?.is_ok())
    }

    async fn reply<F: ChannelFrame>(&mut self) -> Result<F, Refusal> {
        step(self.out.next::<F>()).await?.map_err(|e| match e {
            ChannelError::Frame(_) => unexpected(),
            ChannelError::Io(_) | ChannelError::Closed => lost(),
        })
    }

    /// Gives the helper the time to remove a file it had not finished.
    async fn give_up(mut self) {
        self.stdin = None;
        let _ = tokio::time::timeout(TIDY, self.running.ended()).await;
    }
}

/// Writes one file from the caller's pieces.
pub(crate) async fn put(
    agent: &Agent,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
    put: PutFile,
) -> Result<(), Failed> {
    let mut helper = Helper::file(agent, &put.path, Use::Other)?;
    match put_through(&mut helper, reader, put).await {
        Ok(()) => Ok(writer.send(&DataReply::Done).await?),
        Err(e) => {
            helper.give_up().await;
            Err(e)
        }
    }
}

async fn put_through(
    helper: &mut Helper,
    reader: &mut Reader<Incoming>,
    put: PutFile,
) -> Result<(), Failed> {
    let mut left = put.size;
    let mut open = helper.send(&DataRequest::Put(put)).await?;
    while open {
        // The helper speaks before the end only to refuse.
        let frame = tokio::select! {
            early = helper.out.next::<DataReply>() => {
                return Err(match early {
                    Ok(DataReply::Refused(r)) => r,
                    Ok(_) => unexpected(),
                    Err(_) => lost(),
                }
                .into());
            }
            frame = step(reader.next::<DataRequest>()) => frame??,
        };
        let last = match &frame {
            DataRequest::Chunk(Bytes(bytes)) => {
                let n = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                left = left.checked_sub(n).ok_or_else(|| {
                    refusal(RefusalCode::Invalid, "more bytes came than were announced")
                })?;
                false
            }
            DataRequest::End if left == 0 => true,
            DataRequest::End => {
                let fewer = "fewer bytes came than were announced";
                return Err(refusal(RefusalCode::Invalid, fewer).into());
            }
            _ => {
                let other = "only the file's bytes may follow";
                return Err(refusal(RefusalCode::Invalid, other).into());
            }
        };
        open = helper.send(&frame).await? && !last;
    }
    match helper.reply().await? {
        DataReply::Done => Ok(()),
        DataReply::Refused(r) => Err(r.into()),
        _ => Err(unexpected().into()),
    }
}

/// The next frame of the helper, unless the caller leaves or speaks first.
async fn answer(helper: &mut Helper, reader: &mut Reader<Incoming>) -> Result<DataReply, Failed> {
    tokio::select! {
        reply = helper.reply() => Ok(reply?),
        frame = reader.next::<DataRequest>() => Err(match frame {
            Ok(_) => refusal(RefusalCode::Invalid, "nothing may follow this operation").into(),
            Err(e) => e.into(),
        }),
    }
}

async fn pass_on(writer: &Writer, reply: &DataReply) -> Result<(), Failed> {
    let sent = tokio::time::timeout(STEP, writer.send(reply)).await;
    Ok(sent.map_err(|_| Failed::Gone)??)
}

/// Sends one file, up to its `max_size`.
pub(crate) async fn get(
    agent: &Agent,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
    get: GetFile,
) -> Result<(), Failed> {
    let mut left = get.max_size;
    let mut helper = Helper::file(agent, &get.path, Use::Read)?;
    helper.send(&DataRequest::Get(get)).await?;
    loop {
        let reply = answer(&mut helper, reader).await?;
        match &reply {
            DataReply::Chunk(Bytes(bytes)) => {
                let n = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                left = left.checked_sub(n).ok_or_else(unexpected)?;
            }
            DataReply::Done => return pass_on(writer, &reply).await,
            DataReply::Refused(r) => return Err(r.clone().into()),
            _ => return Err(unexpected().into()),
        }
        pass_on(writer, &reply).await?;
    }
}

/// Sends what a folder holds, up to its `max_entries`.
pub(crate) async fn list(
    agent: &Agent,
    reader: &mut Reader<Incoming>,
    writer: &Writer,
    list: ListFiles,
) -> Result<(), Failed> {
    absolute(&list.path)?;
    let mut left = list.max_entries;
    let mut helper = Helper::files(agent, Path::new("/"), Use::Other)?;
    helper.send(&DataRequest::List(list)).await?;
    loop {
        let reply = answer(&mut helper, reader).await?;
        match &reply {
            DataReply::Entries(entries) => {
                let n = u32::try_from(entries.len()).unwrap_or(u32::MAX);
                left = left.checked_sub(n).ok_or_else(unexpected)?;
                if entries
                    .iter()
                    .any(|e| e.name.is_empty() || e.name.contains('/'))
                {
                    return Err(unexpected().into());
                }
            }
            DataReply::Done => return pass_on(writer, &reply).await,
            DataReply::Refused(r) => return Err(r.clone().into()),
            _ => return Err(unexpected().into()),
        }
        pass_on(writer, &reply).await?;
    }
}

/// The content of the values file. No file is no values.
pub(crate) async fn values(agent: &Agent, file: &Path) -> Result<Vec<u8>, Refusal> {
    let path = file
        .to_str()
        .ok_or_else(|| refusal(RefusalCode::Internal, "the values file's path is not UTF-8"))?;
    let mut helper = Helper::files(agent, Path::new("/"), Use::Read)?;
    let get = GetFile {
        path: path.to_owned(),
        max_size: u64::try_from(MAX_VALUES).unwrap_or(u64::MAX),
    };
    helper.send(&DataRequest::Get(get)).await?;
    let mut values = Vec::new();
    loop {
        match helper.reply().await? {
            DataReply::Chunk(Bytes(bytes)) if values.len() + bytes.len() <= MAX_VALUES => {
                values.extend(bytes);
            }
            DataReply::Done => return Ok(values),
            DataReply::Refused(r) if r.code == RefusalCode::NotFound => return Ok(Vec::new()),
            DataReply::Refused(r) => return Err(r),
            _ => return Err(unexpected()),
        }
    }
}

/// Writes and removes files of the identity directory. Each file is replaced at once; the removals come last.
pub(crate) async fn write_identity(agent: &Agent, put: PutIdentity) -> Result<(), Refusal> {
    let dir = &agent.config().identity_dir;
    let mut limits = agent.config().limits.clone();
    limits.write = vec![dir.clone()];
    let args = [OsStr::new("identity"), dir.as_os_str()];
    let mut helper = Helper::start(agent, &args, limits, Path::new("/"), Use::Other)?;
    // One file a frame: together they could be more than a frame takes.
    let files = put.files.into_iter().map(|file| PutIdentity {
        files: vec![file],
        remove: Vec::new(),
    });
    let removals = PutIdentity {
        files: Vec::new(),
        remove: put.remove,
    };
    for frame in files.chain([removals]) {
        if !helper.send(&ControlRequest::PutIdentity(frame)).await? {
            break;
        }
    }
    helper.stdin = None;
    match helper.reply().await? {
        ControlReply::Done => Ok(()),
        ControlReply::Refused(r) => Err(r),
        _ => Err(unexpected()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The helper runs as the user code does, which may be able to stop it.
    #[tokio::test(start_paused = true)]
    async fn a_step_that_does_not_end_is_given_up() {
        let begun = tokio::time::Instant::now();
        let given_up = step(std::future::pending::<()>()).await;
        assert!(given_up.is_err_and(|r| r.code == RefusalCode::Timeout));
        assert!(begun.elapsed() >= STEP);
    }
}
