// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The check against a real Postgres: the one `KRISHIV_PLATFORM_TEST_DATABASE_URL` names, on this machine.

mod common;

use common::{LIMIT, TestResult, session};
use krishiv_platform_external_postgres::{Reason, pg_check};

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
