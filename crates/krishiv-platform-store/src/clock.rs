// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The clock of decisions, re-exported from `krishiv-platform-types` (where the billing service, which uses only
//! that crate and the generated client, finds it) so the store's callers keep `krishiv_platform_store::clock`.

pub use krishiv_platform_types::clock::{Clock, SystemClock};
