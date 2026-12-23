// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The check against a real Postgres: the one `KRISHIV_PLATFORM_TEST_DATABASE_URL` names, on this machine.

use std::error::Error;
use std::time::Duration;

use krishiv_platform_external_postgres::{
    Client, Egress, Login, Reason, Transport, Zeroizing, connect, pg_check,
};

type TestResult = Result<(), Box<dyn Error>>;

const LIMIT: Duration = Duration::from_secs(20);

async fn session() -> Result<Client, Box<dyn Error>> {
    let url = std::env::var("KRISHIV_PLATFORM_TEST_DATABASE_URL")?;
    // postgres://user:password@host:port/database
    let parts = || {
        let (_, rest) = url.split_once("://")?;
        let (who, at) = rest.rsplit_once('@')?;
        let (user, password) = who.split_once(':')?;
        let (address, database) = at.split_once('/')?;
        let (host, port) = address.rsplit_once(':')?;
        Some((user, password, host, port.parse::<u16>().ok()?, database))
    };
    let (user, password, host, port, database) = parts().ok_or("the URL has another form")?;
    let egress = Egress {
        deny: Vec::new(),
        allow_loopback: true,
    };
    let socket = egress.reach(host, port, LIMIT).await?;
    let login = Login {
        user: user.to_owned(),
        password: Zeroizing::new(password.to_owned()),
        database: database.to_owned(),
        application_name: "krishiv:test".to_owned(),
    };
    let (client, driver) = connect(socket, Transport::Loopback, &login, 1 << 20, LIMIT).await?;
    tokio::spawn(driver);
    Ok(client)
}

#[tokio::test]
async fn the_check_reads_the_server_and_leaves_no_setting_behind() -> TestResult {
    let client = session().await?;
    let check = pg_check::check(&client, LIMIT).await?;
    let facts = &check.facts;
    assert!(!facts.server_version.is_empty());
    assert!(facts.superuser && facts.create && !facts.is_replica);
    assert_eq!(facts.service, "self_run");
    assert!(facts.system_identifier.is_some());
    assert_eq!(check.warnings.len(), 1);
    let after = client
        .query_one(
            "SELECT current_setting('statement_timeout'), current_setting('transaction_read_only')",
            &[],
        )
        .await?;
    assert_eq!(after.get::<_, &str>(0), "0");
    assert_eq!(after.get::<_, &str>(1), "off");
    Ok(())
}

#[tokio::test]
async fn a_failed_statement_gives_its_code_and_no_word_of_the_server() -> TestResult {
    let client = session().await?;
    for (code, word) in [
        ("23505", "server_error(23505)"),
        ("42501", "permission_denied"),
    ] {
        let statement = format!(
            "DO $$ BEGIN RAISE EXCEPTION 'secret words' \
             USING ERRCODE = '{code}', DETAIL = 'Key (email)=(a@b.c)'; END $$"
        );
        let error = client
            .batch_execute(&statement)
            .await
            .err()
            .ok_or("the statement did not fail")?;
        let reason = Reason::of_query(&error);
        assert_eq!(reason.to_string(), word);
        let shown = format!("{reason:?}");
        assert!(
            !shown.contains("secret") && !shown.contains("a@b.c"),
            "{shown}"
        );
    }
    Ok(())
}
