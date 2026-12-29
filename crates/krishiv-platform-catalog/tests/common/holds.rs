// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The `HoldsCheck` of the tests that mount the files routes.

use krishiv_platform_api::Caller;
use krishiv_platform_api::access::{HoldsCheck, HoldsFuture};

/// Holds every right it is asked about: the route's gate is the test's own.
pub(crate) struct HoldsAll;

impl HoldsCheck for HoldsAll {
    fn holds<'a>(
        &'a self,
        _: &'a Caller,
        _: &'static str,
        _: &'static str,
        _: &'a [(String, String)],
    ) -> HoldsFuture<'a> {
        Box::pin(async { Ok(true) })
    }
}
