// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform's one mail sender. An organization names its own mail server ([`Server`]); a caller writes
//! a [`Mail`] and [`Sender::send`] hands it to that server, or answers a [`Failure`] from a closed list.
//!
//! **The address is judged as every address from data** (`krishiv-platform-outbound`): the name is resolved once, every
//! address must pass, and the connection goes to the judged one. **TLS is checked against the public roots** and is
//! never optional: a server that offers no STARTTLS is a failure, not a clear-text exchange. Clear text
//! ([`Encryption::None`]) is only for a host the operator named, and never carries a password.
//!
//! **What a mail server says is not repeated.** Its text can hold what we sent (the password, a sign-in link), so a
//! failure is the step that failed and the reply's number.
//!
//! This crate has no store: who may set a server and where its password is kept is `krishiv-platform-identity`'s.

mod message;
mod send;
mod server;

pub use message::{Mail, escape_html};
pub use send::{Failure, Reason, Sender, Trust};
pub use server::{Encryption, PORTS, Problem, Server};
