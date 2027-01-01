// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! OpenLineage export (LI-3a): a workspace's finished runs, sent to an address that an admin gave.
//!
//! - [`routes`]: the workspace's setting and its connection test.
//! - [`sealer`]: the seal of the header's value.
//! - [`store`]: the setting's row, the turn that holds it, and the reads of a run.
//! - [`resolve`]: one run's rows as an OpenLineage run.
//! - [`sender`]: the loop.
//!
//! **The queue is the lineage itself.** A cursor over `lineage_events.position` says what was sent, so nothing is
//! written when lineage is recorded, and a receiver that is slow or gone never holds up a run.

pub(crate) mod resolve;
pub(crate) mod routes;
pub(crate) mod sealer;
pub(crate) mod sender;
pub(crate) mod store;

#[cfg(test)]
mod tests;

/// The scheme, host and port of an address in the parser's one spelling, which is how it is stored.
pub(crate) fn origin(url: &str) -> &str {
    let host = url.find("://").map_or(0, |at| at + 3);
    let end = url[host..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |at| host + at);
    &url[..end]
}
