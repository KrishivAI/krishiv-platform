// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Krishiv Data Platform's one client for a customer's Postgres. Our own database is the store's, through `sqlx`;
//! nothing here reaches it.
//!
//! `tokio-postgres` answers whatever sign-in the server asks for: it sends the password itself when asked for
//! cleartext, and an MD5 of it when asked for MD5. So the driver never reads the socket. It reads [`guard`]'s
//! stream, which passes a SCRAM exchange on and ends the connection at anything else, before the driver sees it.
//! [`tls`] checks the server's certificate and gives the driver the hash that channel binding signs. [`connect()`]
//! puts the two together on a socket that [`egress`] opened to an address it checked. A failure is told as a [`Reason`].
//!
//! The driver's `runtime` feature is off, so its own `connect`, which would open a socket without the guard, does
//! not exist. Depending on the driver anywhere else is a `[[forbidden]]` line in `xtask/layers.toml`.

pub mod connect;
pub mod egress;
pub mod error;
pub mod guard;
pub mod listing;
pub mod pg_check;
pub mod reason;
pub mod slot;
pub mod slot_read;
pub mod tls;

pub use connect::{Driver, Login, Transport, connect};
pub use egress::Egress;
pub use error::{Asked, ConnectError, Refusal};
pub use reason::Reason;
pub use tls::{Roots, ServerTls, Verify};
pub use tokio_postgres::{Client, Error, Row, types};
pub use zeroize::Zeroizing;
