// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The frames of the two channels and what they carry. A payload is JSON, except for streamed bytes, which are sent
//! as they are.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::frame::{ChannelFrame, FrameError};

/// Text that is never printed: a credential, or the content of an identity file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Sensitive(String);

impl Sensitive {
    /// Wraps a value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value. Never log it, and compare a credential by its hash in constant time, not with `==`.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Streamed content. Its `Debug` shows the length only: it is the customer's.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

/// Why a text is not a [`FileName`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a file name is 1 to {max} of the characters a-z, A-Z, 0-9, `.`, `_` and `-`, and does not start with `.`",
    max = FileName::MAX_LEN
)]
pub struct FileNameError;

/// The name of one file of the identity directory. It cannot name another directory: it holds no `/` and does not
/// start with `.`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct FileName(String);

impl FileName {
    /// The longest name.
    pub const MAX_LEN: usize = 128;

    /// The files the platform writes itself; a caller's secret file may not take one of these names.
    pub const PLATFORM: &[&str] = &["token", "internal-token", "trust.pem", "endpoints.json"];

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the platform writes this file itself ([`FileName::PLATFORM`]).
    #[must_use]
    pub fn is_platform(&self) -> bool {
        Self::PLATFORM.contains(&self.as_str())
    }
}

impl TryFrom<String> for FileName {
    type Error = FileNameError;

    fn try_from(text: String) -> Result<Self, FileNameError> {
        let ok = !text.is_empty()
            && text.len() <= Self::MAX_LEN
            && !text.starts_with('.')
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if ok {
            Ok(Self(text))
        } else {
            Err(FileNameError)
        }
    }
}

impl std::str::FromStr for FileName {
    type Err = FileNameError;

    fn from_str(text: &str) -> Result<Self, FileNameError> {
        Self::try_from(text.to_owned())
    }
}

impl From<FileName> for String {
    fn from(name: FileName) -> Self {
        name.0
    }
}

/// The credential a control connection opens with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Credential {
    /// The one given at create, good for the first connection only. With it comes the credential that replaces it.
    ///
    /// When the answer to that connection is lost, the sender cannot know whether the agent took `control`. It tries
    /// `Bootstrap` again and, on [`RefusalCode::NotAllowed`], [`Self::Control`].
    Bootstrap {
        /// The credential given at create.
        bootstrap: Sensitive,
        /// What later connections present. The agent keeps it in memory and refuses `bootstrap` from then on.
        control: Sensitive,
    },
    /// The credential set by the first connection.
    Control(Sensitive),
}

/// The first frame of a control connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    /// [`crate::VERSION`] of the sender.
    pub version: u16,
    /// The sandbox the sender means (`sbx_...`): an agent of another one refuses.
    pub sandbox: String,
    /// The credential.
    pub credential: Credential,
}

/// The first frame of a data connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenData {
    /// [`crate::VERSION`] of the sender.
    pub version: u16,
    /// The sandbox the sender means (`sbx_...`).
    pub sandbox: String,
    /// The credential set by the first control connection. The manager shows it: its certificate alone opens no data
    /// channel. A caller of the control channel that shows it may only put files into the home, also before the
    /// identity, and get them from there. Whoever has the data channel's own role has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<Sensitive>,
}

/// The answer to [`Open`] and [`OpenData`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    /// The version the agent speaks on this connection: at most the sender's.
    pub version: u16,
}

/// One file of the identity directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityFile {
    /// Its name.
    pub name: FileName,
    /// Its whole content.
    pub content: Sensitive,
}

/// Write files of the identity directory, each replaced atomically. The first one lets the user code start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PutIdentity {
    /// The files to write. A file not named here stays as it is.
    pub files: Vec<IdentityFile>,
    /// The files to delete; a file that is not there is no error.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<FileName>,
}

/// Set the hard deadline, which the agent holds by its own clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetDeadline {
    /// Milliseconds since 1970-01-01 UTC.
    pub at_ms: i64,
}

/// End the user code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    /// How long the user code has after `SIGTERM` before it is killed, in milliseconds.
    pub grace_ms: u32,
}

/// Where the user code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserState {
    /// The agent waits for the first [`PutIdentity`].
    Waiting,
    /// The user code runs, or, in a sandbox without a command of its own, may be started.
    Ready,
    /// The sandbox's command has ended.
    Ended,
    /// A state of a newer agent. It says nothing about the code: the reader keeps the state it knew.
    #[serde(other)]
    Unknown,
}

/// How the user code ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", from = "WireEnd")]
pub enum End {
    /// It exited with this code.
    Exited(i32),
    /// A signal ended it.
    Signalled(i32),
    /// It was killed for using more memory than the sandbox has.
    OutOfMemory,
    /// The hard deadline ended it.
    Deadline,
    /// It ended in a way only a newer agent knows, or one that cannot be read. Never a success.
    Unknown,
}

/// [`End`] as it is read: whatever is not one of the known ends is [`End::Unknown`], so that a newer agent's word for
/// it does not cost the whole report. (`serde(other)` takes a bare word only, not one with a value.)
#[derive(Deserialize)]
#[serde(untagged)]
enum WireEnd {
    Known(KnownEnd),
    Other(serde::de::IgnoredAny),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum KnownEnd {
    Exited(i32),
    Signalled(i32),
    OutOfMemory,
    Deadline,
}

impl From<WireEnd> for End {
    fn from(read: WireEnd) -> Self {
        match read {
            WireEnd::Known(KnownEnd::Exited(code)) => Self::Exited(code),
            WireEnd::Known(KnownEnd::Signalled(signal)) => Self::Signalled(signal),
            WireEnd::Known(KnownEnd::OutOfMemory) => Self::OutOfMemory,
            WireEnd::Known(KnownEnd::Deadline) => Self::Deadline,
            WireEnd::Other(_) => Self::Unknown,
        }
    }
}

/// What a sandbox's server writes to its standard input when it starts to work. See
/// [`SandboxCommand::port`](crate::SandboxCommand::port).
pub const SERVER_BUSY: u8 = b'1';
/// What it writes there when it has nothing to do any more.
pub const SERVER_IDLE: u8 = b'0';

/// The agent's report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    /// Where the user code is.
    pub state: UserState,
    /// How it ended, once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<End>,
    /// When it ended, in milliseconds since 1970-01-01 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    /// Whether the user code is working: a command that is the work runs, an operation of the data channel does, or the
    /// sandbox's server says so. A busy sandbox is never idle. An open [`DataRequest::Connect`] alone is not work.
    pub busy: bool,
    /// When the user code last did something, in milliseconds since 1970-01-01 UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_activity_ms: Option<i64>,
}

/// Why the agent did not do what was asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The version, the sandbox or the credential of the first frame is wrong. Which one is not said.
    NotAllowed,
    /// The request does not fit the sandbox's state: an exec before the identity directory is there.
    NotReady,
    /// The sandbox is stopping.
    Stopping,
    /// The path names nothing.
    NotFound,
    /// The request is malformed, or its path is one the user code may not use.
    Invalid,
    /// A time limit passed.
    Timeout,
    /// The file helper ended before its answer.
    HelperLost,
    /// A size or count limit.
    TooLarge,
    /// The agent failed.
    Internal,
    /// A code of a newer agent.
    #[serde(other)]
    Unknown,
}

/// A request that was not done.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// Why, for the program.
    pub code: RefusalCode,
    /// Why, for a person. Never content, never a credential.
    pub message: String,
}

/// Run a command as the sandbox's user.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exec {
    /// The program and its arguments.
    pub argv: Vec<String>,
    /// Variables added to the sandbox's own. Never a secret.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The folder it starts in; the sandbox's home without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// How long it may run, in milliseconds; without one, as long as the sandbox.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl fmt::Debug for Exec {
    // The command and its variables are the customer's: counted, not shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exec")
            .field("argv", &self.argv.len())
            .field("env", &self.env.len())
            .field("timeout_ms", &self.timeout_ms)
            .finish_non_exhaustive()
    }
}

/// Write one file: its bytes follow in [`DataRequest::Chunk`] frames, then [`DataRequest::End`].
///
/// With a path below the home, the one operation that the agent also takes before the identity files, and only from a
/// caller that may use the control channel too: what a task's command reads is then there when it starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PutFile {
    /// The absolute path in the sandbox, or a path below its home, without empty parts, `.` and `..`. The folders a path
    /// below the home lacks are made, and no link on it is followed.
    pub path: String,
    /// The size. Fewer or more bytes before the end is an error, and the file is not replaced.
    pub size: u64,
    /// The permission bits.
    pub mode: u32,
}

/// Read one file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetFile {
    /// The absolute path in the sandbox, or a path below its home, as in [`PutFile`].
    pub path: String,
    /// The most bytes to send; a larger file is [`RefusalCode::TooLarge`].
    pub max_size: u64,
}

/// List one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFiles {
    /// The absolute path in the sandbox.
    pub path: String,
    /// The most entries to answer; a larger folder is [`RefusalCode::TooLarge`].
    pub max_entries: u32,
}

/// What an [`Entry`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A folder.
    Folder,
    /// A symbolic link, which is not followed.
    Link,
    /// Anything else (a pipe, a socket, a device).
    #[serde(other)]
    Other,
}

/// One entry of a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Its name. A name that is not UTF-8 has its bad bytes replaced, so it may not open again.
    pub name: String,
    /// What it is.
    pub kind: EntryKind,
    /// A file's size.
    pub size: u64,
}

fn to_json<T: Serialize>(value: &T) -> Result<Vec<u8>, FrameError> {
    serde_json::to_vec(value).map_err(|_| FrameError::Unencodable)
}

fn from_json<T: DeserializeOwned>(kind: u8, payload: &[u8]) -> Result<T, FrameError> {
    serde_json::from_slice(payload).map_err(|e| FrameError::malformed(kind, &e))
}

/// Declares one set of frames. `json` carries a JSON payload, `bytes` the bytes as they are, `empty` nothing.
macro_rules! frames {
    (
        $(#[$meta:meta])*
        $name:ident, kinds $kinds:expr, max $max:expr;
        json { $( $(#[$jm:meta])* $jv:ident($jt:ty) = $jk:literal, )* }
        bytes { $( $(#[$bm:meta])* $bv:ident = $bk:literal, )* }
        empty { $( $(#[$em:meta])* $ev:ident = $ek:literal, )* }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub enum $name {
            $( $(#[$jm])* $jv($jt), )*
            $( $(#[$bm])* $bv(Bytes), )*
            $( $(#[$em])* $ev, )*
        }

        impl ChannelFrame for $name {
            const KINDS: std::ops::RangeInclusive<u8> = $kinds;
            const MAX_LEN: usize = $max;

            fn kind(&self) -> u8 {
                match self {
                    $( Self::$jv(_) => $jk, )*
                    $( Self::$bv(_) => $bk, )*
                    $( Self::$ev => $ek, )*
                }
            }

            fn payload(&self) -> Result<Vec<u8>, FrameError> {
                match self {
                    $( Self::$jv(value) => to_json(value), )*
                    $( Self::$bv(bytes) => Ok(bytes.0.clone()), )*
                    $( Self::$ev => Ok(Vec::new()), )*
                }
            }

            fn read(kind: u8, payload: &[u8]) -> Result<Self, FrameError> {
                match kind {
                    $( $jk => from_json(kind, payload).map(Self::$jv), )*
                    $( $bk => Ok(Self::$bv(Bytes(payload.to_vec()))), )*
                    $( $ek if payload.is_empty() => Ok(Self::$ev),
                       $ek => Err(FrameError::Malformed { kind, line: 0, column: 0 }), )*
                    _ => Err(FrameError::UnknownKind(kind)),
                }
            }
        }
    };
}

/// The largest control frame: the identity directory with its secret files and trust roots.
const MAX_CONTROL: usize = 1024 * 1024;
/// The largest data frame. A file or an output is sent in many.
const MAX_DATA: usize = 256 * 1024;

frames! {
    /// What the sandbox manager sends on the control channel.
    ControlRequest, kinds 0x01..=0x1f, max MAX_CONTROL;
    json {
        /// The first frame of the connection.
        Open(Open) = 0x01,
        /// Write the identity directory. Answered with [`ControlReply::Done`].
        PutIdentity(PutIdentity) = 0x02,
        /// Set the hard deadline. Answered with [`ControlReply::Done`].
        SetDeadline(SetDeadline) = 0x03,
        /// End the user code. Answered with [`ControlReply::Status`] once it has ended.
        Stop(Stop) = 0x04,
    }
    bytes {}
    empty {
        /// Ask for [`ControlReply::Status`].
        Status = 0x05,
        /// Ask for the values the task left, once it has ended. Answered with [`ControlReply::Values`]; refused with
        /// [`RefusalCode::NotReady`] while it runs, [`RefusalCode::NotFound`] when it left none and
        /// [`RefusalCode::TooLarge`] when they are over [`MAX_VALUES`](crate::MAX_VALUES).
        Values = 0x06,
    }
}

frames! {
    /// What the agent answers on the control channel: one frame to each request, in order.
    ControlReply, kinds 0x20..=0x3f, max MAX_CONTROL;
    json {
        /// The connection is open.
        Opened(Opened) = 0x20,
        /// The report.
        Status(Status) = 0x21,
        /// The request was not done.
        Refused(Refusal) = 0x22,
    }
    bytes {
        /// The values the task left, as it wrote them: user content, not checked by the agent.
        Values = 0x24,
    }
    empty {
        /// The request was done.
        Done = 0x23,
    }
}

frames! {
    /// What the data-plane role sends on the data channel: [`DataRequest::Open`], one operation, and its input.
    /// Closing the connection ends the operation and, for an exec, the command.
    DataRequest, kinds 0x40..=0x5f, max MAX_DATA;
    json {
        /// The first frame of the connection.
        Open(OpenData) = 0x40,
        /// Run a command; its input follows in [`DataRequest::Chunk`] frames, then [`DataRequest::End`].
        Exec(Exec) = 0x41,
        /// Write a file.
        Put(PutFile) = 0x42,
        /// Read a file.
        Get(GetFile) = 0x43,
        /// List a folder.
        List(ListFiles) = 0x44,
    }
    bytes {
        /// Input of the command, the next bytes of the file, or the next bytes for the server.
        Chunk = 0x45,
    }
    empty {
        /// No more input.
        End = 0x46,
        /// Connect to the sandbox's server ([`SandboxCommand::port`](crate::SandboxCommand::port)). It names no port: no
        /// other can be reached. Answered with [`DataReply::Connected`]; then bytes go both ways in `Chunk` frames until
        /// the server closes its side, which is [`DataReply::Done`]. [`DataRequest::End`] closes the caller's side only.
        ///
        /// Refused with [`RefusalCode::NotReady`] while the server does not listen yet, and with
        /// [`RefusalCode::NotFound`] in a sandbox that has none or whose server has ended.
        Connect = 0x47,
    }
}

frames! {
    /// What the agent answers on the data channel.
    DataReply, kinds 0x60..=0x7f, max MAX_DATA;
    json {
        /// The connection is open.
        Opened(Opened) = 0x60,
        /// The command has ended, after its last output. The operation is over.
        Exited(End) = 0x61,
        /// Some entries of the folder; more frames may follow before [`DataReply::Done`].
        Entries(Vec<Entry>) = 0x62,
        /// The operation was not done, or stopped part way. It is over.
        Refused(Refusal) = 0x63,
    }
    bytes {
        /// Standard output of the command.
        Stdout = 0x64,
        /// Standard error of the command.
        Stderr = 0x65,
        /// The next bytes of the file, or from the server.
        Chunk = 0x66,
    }
    empty {
        /// The file is stored, all of it or of the list was sent, or the server sends no more. The operation is over.
        Done = 0x67,
        /// The connection to the server is open.
        Connected = 0x68,
    }
}
