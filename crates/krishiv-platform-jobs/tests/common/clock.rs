// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The database's clock, for the tests that bound what a write stored.

use std::error::Error;

use krishiv_platform_testkit::TestDb;

use crate::common::{Workspace, texts};

/// The database's time as text: taken before a write, it bounds what the write stored.
pub(crate) async fn db_now(db: &TestDb, w: Workspace) -> Result<String, Box<dyn Error>> {
    let now = texts(db, w, "SELECT clock_timestamp()::text").await?;
    Ok(now.into_iter().next().ok_or("no time")?)
}
