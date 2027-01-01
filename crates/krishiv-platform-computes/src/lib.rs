// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The compute manager module.
//!
//! So far the store-free core of CM-T2: the member state machine, the compute's state for the page and the router,
//! `start_refusal` and the start gate, and what `platformd` does with each member at start. CM-T3: the backend
//! interface and its conformance suite, and the `registered` backend's health state and refusals, which has no
//! members and so no `ComputeBackend`, and the `local` backend in its form without a delegated cgroup. CM-T4: the
//! reconcile loop's store, the claim, fence and fenced writes over `compute_claims`, its plan, the executor that runs
//! the plan against a backend, and the loop that drives it (`LISTEN` and the 10 s timer). HQ1-1: the temporary
//! statement routes' row ([`statements`]) and the routes themselves ([`statement_api`]).
//!
//! CM-T6, CM-T7 and CM-T10 add the store-free rules on CM-T1's columns: the size list and the install's budget,
//! limits, profiles and the workspace's idle defaults, engine channels and pins, and the billing intervals'
//! rules with the open edition's Usage feed.

pub mod admission;
pub mod adopt;
pub mod allowlist;
pub mod auto;
pub mod auto_concurrency;
pub mod auto_idle;
pub mod auto_loop;
pub mod billing;
pub mod catalog_settings;
pub mod claims;
pub mod compute_api;
pub mod compute_state;
pub mod customer_code;
pub mod engine;
pub mod health;
pub mod home;
pub mod local;
pub mod member;
pub mod operations;
pub mod orphans;
pub mod pass;
pub mod policy;
pub mod quota;
pub mod reconcile;
pub mod refusal;
pub mod registered;
pub mod registered_url;
pub mod replace;
pub mod resource_groups;
pub mod router_records;
pub mod router_stream;
pub mod router_table;
pub mod serve;
pub mod settings;
pub mod sizes;
pub mod start;
pub mod start_queue;
pub mod statement_api;
mod statement_history;
pub mod statement_token;
pub mod statements;
pub mod stored_engines;
pub mod stored_limits;
mod upgrade;
pub mod wake_route;

/// The backend interface, in its own crate so backend crates need no store.
pub use krishiv_platform_compute_backend as backend;
/// The backend conformance suite, in its own crate beside the interface.
pub use krishiv_platform_compute_conformance as conformance;

use std::fmt;

use krishiv_platform_store::owned::OwnedKind;

/// The computes' owned kind (each module registers its owned kinds): a compute
/// and its `owner_principal`; a change of owner raises `generation`, the `ETag`.
pub const OWNED_KINDS: &[OwnedKind] = &[OwnedKind {
    table: "computes",
    kind: "'compute'",
    owner: "owner_principal",
    touch: "generation = generation + 1, updated_at = now()",
    live: "deleted_at IS NULL",
}];

/// A stored word that names no known value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    what: &'static str,
    word: String,
}

impl ParseError {
    fn new(what: &'static str, word: &str) -> Self {
        Self {
            what,
            word: word.to_owned(),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown {}: {:?}", self.what, self.word)
    }
}

impl std::error::Error for ParseError {}

#[cfg(test)]
mod tests {
    use super::ParseError;

    #[test]
    fn parse_error_names_the_word() {
        let e = ParseError::new("member state", "Running");
        assert_eq!(e.to_string(), "unknown member state: \"Running\"");
    }
}
