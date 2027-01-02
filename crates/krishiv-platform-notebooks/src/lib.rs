// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The notebooks module: a person's session for a notebook, its kernels, the tickets the data plane takes, and who is
//! editing a file. It holds ids, states and times only: no code, output or other content of a notebook is in a row,
//! an event, an audit record or a log line of this crate.

pub mod housekeeping;
pub mod internal;
pub mod kernels;
pub mod presence;
pub mod routes;
mod run;
pub mod seams;
pub mod sessions;
pub mod shapes;
pub mod tickets;

mod common;

pub use common::{MAX_SAVE_BYTES, Notebooks};
pub use run::{KERNELS_PER_PERSON, KERNELS_PER_WORKSPACE};
