// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! What is said to `krishiv-sandboxd`, the agent inside every sandbox, on its two channels. An Apache-2.0 island
//! crate (`licensing.toml`): the agent ships inside images customers extend, and links no platform crate.
//!
//! - The **control channel** belongs to the sandbox manager: the identity directory, the deadline, the status and
//!   the stop ([`ControlRequest`], [`ControlReply`]). It carries tokens, times and states, and one piece of a
//!   sandbox's content: the values a task leaves behind ([`ControlReply::Values`]), at most [`MAX_VALUES`] bytes and
//!   only when asked for. Whoever asks treats them as untrusted input.
//! - The **data channel** belongs to the data-plane role that uses the sandbox: a command with its input and output,
//!   files, and connections to the sandbox's server ([`DataRequest`], [`DataReply`]). One connection carries one
//!   operation. A task has no such role. There the sandbox manager may be let in, for the files the command starts
//!   with and those it leaves.
//!
//! The two sets of frames share no kind byte, so a content operation sent on the control channel (or the reverse)
//! does not decode: it is [`FrameError::WrongChannel`], whatever the credential was.
//!
//! [`AgentConfig`] is what the agent is started with, and [`Endpoints`] the one file of the identity directory whose
//! content the agent reads.
//!
//! This crate does no I/O: [`encode`] makes the bytes, [`decode`] reads the first frame of a buffer. Who is on the
//! other side (certificates, the credential of [`Open`]) is checked by the callers.

mod config;
mod end_record;
mod endpoints;
mod frame;
mod message;

/// The most bytes of [`ControlReply::Values`]. A task that leaves more gets [`RefusalCode::TooLarge`], never a part.
pub const MAX_VALUES: usize = 64 * 1024;

pub use config::{
    AgentConfig, ConfigError, Endpoint, Landlock, SandboxCommand, SandboxLimits, SandboxUser,
    check_argv, check_env, start_note,
};
pub use end_record::EndRecord;
pub use endpoints::{Endpoints, EndpointsError, ServiceEndpoint, ServiceKind};
pub use frame::{ChannelFrame, FrameError, HEADER_LEN, decode, encode};
pub use message::{
    Bytes, ControlReply, ControlRequest, Credential, DataReply, DataRequest, End, Entry, EntryKind,
    Exec, FileName, FileNameError, GetFile, IdentityFile, ListFiles, Open, OpenData, Opened,
    PutFile, PutIdentity, Refusal, RefusalCode, SERVER_BUSY, SERVER_IDLE, Sensitive, SetDeadline,
    Status, Stop, UserState,
};

/// The protocol's version, sent in the first frame of every connection ([`Open`], [`OpenData`]) and answered in
/// [`Opened`]. An added field or frame kind keeps it: an unknown field is ignored, and an unknown kind is
/// [`FrameError::UnknownKind`]. A change of meaning raises it.
pub const VERSION: u16 = 1;
