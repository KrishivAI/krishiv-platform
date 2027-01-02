// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Sessions on the Postgres `KRISHIV_PLATFORM_TEST_DATABASE_URL` names, on this machine.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_external_postgres::{Client, Egress, Login, Transport, Zeroizing, connect};

pub(crate) type TestResult = Result<(), Box<dyn Error>>;

pub(crate) const LIMIT: Duration = Duration::from_secs(20);

/// A session of the URL's own user, in its database.
pub(crate) async fn session() -> Result<Client, Box<dyn Error>> {
    session_as(None, None).await
}

/// A session of `user` with its password, or of the URL's own, in `database` or the URL's own.
pub(crate) async fn session_as(
    user: Option<(&str, &str)>,
    database: Option<&str>,
) -> Result<Client, Box<dyn Error>> {
    let url = std::env::var("KRISHIV_PLATFORM_TEST_DATABASE_URL")?;
    // postgres://user:password@host:port/database
    let parts = || {
        let (_, rest) = url.split_once("://")?;
        let (who, at) = rest.rsplit_once('@')?;
        let (address, database) = at.split_once('/')?;
        let (host, port) = address.rsplit_once(':')?;
        Some((
            who.split_once(':')?,
            host,
            port.parse::<u16>().ok()?,
            database,
        ))
    };
    let (owner, host, port, own) = parts().ok_or("the URL has another form")?;
    let (user, password) = user.unwrap_or(owner);
    let egress = Egress {
        deny: Vec::new(),
        allow_loopback: true,
    };
    let socket = egress.reach(host, port, LIMIT).await?;
    let login = Login {
        user: user.to_owned(),
        password: Zeroizing::new(password.to_owned()),
        database: database.unwrap_or(own).to_owned(),
        application_name: "krishiv:test".to_owned(),
    };
    let (client, driver) = connect(socket, Transport::Loopback, &login, 1 << 20, LIMIT).await?;
    tokio::spawn(driver);
    Ok(client)
}
