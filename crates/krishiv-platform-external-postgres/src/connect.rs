// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! One connection to a customer's Postgres, over a socket the caller opened to an address it has checked.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio_postgres::config::SslMode;
use tokio_postgres::{Client, Config, NoTls};

use crate::error::ConnectError;
use crate::guard::Guard;
use crate::tls::{Connector, ServerTls};

/// Who signs in, and to which database.
#[derive(Clone)]
pub struct Login {
    /// The role.
    pub user: String,
    /// Its password.
    pub password: String,
    /// The database.
    pub database: String,
    /// What the database's own logs and `pg_stat_activity` show for this session.
    pub application_name: String,
}

impl fmt::Debug for Login {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Login")
            .field("user", &self.user)
            .field("database", &self.database)
            .field("application_name", &self.application_name)
            .finish_non_exhaustive()
    }
}

/// How the connection is protected.
#[derive(Clone, Debug)]
pub enum Transport {
    /// TLS with a checked certificate; a server without TLS is refused.
    Tls(ServerTls),
    /// No TLS, for a database on this machine under `krishiv dev`. Refused when the socket's other end is another one.
    Loopback,
}

/// The connection's work: the [`Client`] answers only while this runs, so the caller spawns it.
pub type Driver = Pin<Box<dyn Future<Output = Result<(), tokio_postgres::Error>> + Send>>;

/// Signs in over `socket` with SCRAM-SHA-256, with channel binding where the server offers it. The server gets
/// nothing that holds the password, whatever it asks for. One message from it may announce up to `max_message` bytes.
///
/// # Errors
/// The [`ConnectError`] that ended the attempt; [`ConnectError::Timeout`] when it took longer than `limit`.
pub async fn connect(
    socket: TcpStream,
    transport: Transport,
    login: &Login,
    max_message: usize,
    limit: Duration,
) -> Result<(Client, Driver), ConnectError> {
    // The driver takes the name of this process's user when it has none.
    if login.user.is_empty() {
        return Err(ConnectError::Settings("the connection names no user"));
    }
    // The server takes the user's name when it has none.
    if login.database.is_empty() {
        return Err(ConnectError::Settings("the connection names no database"));
    }
    if [&login.user, &login.database, &login.application_name]
        .iter()
        .any(|value| value.contains('\0'))
    {
        return Err(ConnectError::Settings(
            "the user, the database or the application name holds a zero byte",
        ));
    }
    let mut config = Config::new();
    config
        .user(&login.user)
        .password(&login.password)
        .dbname(&login.database)
        .application_name(&login.application_name);
    tokio::time::timeout(limit, sign_in(socket, transport, config, max_message))
        .await
        .map_err(|_| ConnectError::Timeout)?
}

async fn sign_in(
    socket: TcpStream,
    transport: Transport,
    mut config: Config,
    max_message: usize,
) -> Result<(Client, Driver), ConnectError> {
    let failed = |e: tokio_postgres::Error| ConnectError::from_driver(&e);
    match transport {
        Transport::Tls(tls) => {
            config.ssl_mode(SslMode::Require);
            let connector = Connector { tls, max_message };
            let (client, driver) = config
                .connect_raw(socket, connector)
                .await
                .map_err(failed)?;
            Ok((client, Box::pin(driver)))
        }
        Transport::Loopback => {
            let peer = socket.peer_addr().map_err(|_| ConnectError::Lost)?;
            if !peer.ip().to_canonical().is_loopback() {
                return Err(ConnectError::NotLoopback);
            }
            config.ssl_mode(SslMode::Disable);
            let (client, driver) = config
                .connect_raw(Guard::new(socket, max_message), NoTls)
                .await
                .map_err(failed)?;
            Ok((client, Box::pin(driver)))
        }
    }
}
