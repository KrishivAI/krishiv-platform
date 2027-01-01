// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a test of a connection found, in our own words. The data plane sends one word per check and the SQLSTATE;
//! the text that people read is made here, so nothing that the customer's server said can reach an answer.

use krishiv_platform_types::{ApiError, ErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::field;

/// The class of a test that ran and found that the connection cannot read.
pub const TEST_FAILED: &str = "KRISHIV_CONNECTION_TEST_FAILED";

/// The check that informs only: a connection reads without it.
const INFORMS: &str = "cdc_setup";

/// How one check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    /// It is as it should be.
    Passed,
    /// It is not; the reason says why.
    Failed,
    /// It was not looked at, because an earlier check failed.
    NotRun,
}

/// One check of a test, as the data plane reports it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportedCheck {
    /// The check's name in the kind's manifest.
    pub name: String,
    /// How it ended.
    pub result: CheckResult,
    /// Why it failed: one of the words the platform knows. Required for a failed check, refused for another.
    #[serde(default)]
    pub reason: Option<String>,
    /// The SQLSTATE of the server's refusal, when there was one.
    #[serde(default)]
    pub sqlstate: Option<String>,
}

/// What a test found.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// The operation's progress: every check of the kind.
    pub progress: Value,
    /// The failure of the first check that has to pass and did not, without its support id.
    pub failure: Option<Value>,
}

/// What a reason means, and what to do about it.
pub(super) fn words(reason: &str) -> Option<(&'static str, &'static str)> {
    Some(match reason {
        "dns_failed" => (
            "The server's name was not found.",
            "Check the host. A private name must resolve where the platform's data plane runs.",
        ),
        "tcp_refused" => (
            "Nothing answers on this host and port.",
            "Check the port, and that the server listens on this address.",
        ),
        "tcp_timeout" => (
            "The server did not answer in time.",
            "Allow the platform's data plane in the server's firewall, and check the host and the port.",
        ),
        "egress_refused" => (
            "The platform does not connect to this address.",
            "Ask the platform's administrator which addresses are refused (`egress_deny`).",
        ),
        "tls_failed" => (
            "No trusted TLS connection could be made.",
            "Turn on TLS on the server, with a certificate from an authority that the platform trusts.",
        ),
        "ca_unusable" => (
            "The connection's certificate authority cannot be used.",
            "Give the connection the certificate of the authority that signed the server's (`tls_ca`), as PEM. \
             `verify-ca` needs one.",
        ),
        "tls_name_mismatch" => (
            "The server's certificate is for another name.",
            "Use a host name that the certificate has, or give the server a certificate for this one.",
        ),
        "auth_failed" => (
            "The server refused the user or the password.",
            "Check the user, and the value of the secret.",
        ),
        "auth_method_refused" => (
            "The server asks for the password in a way that the platform refuses.",
            "Use `scram-sha-256` with 4096 to 100000 rounds for this user, and set its password again.",
        ),
        "database_missing" => (
            "The server has no database of this name.",
            "Check the database's name.",
        ),
        "permission_denied" => (
            "The user may not do this.",
            "Grant the user CONNECT on the database, USAGE on its schemas and SELECT on their tables.",
        ),
        "cap_busy" => (
            "The connection's sessions are all in use.",
            "Try again, or raise `read.max_sessions`.",
        ),
        "worker_lost" => (
            "The data plane stopped during the test.",
            "Test the connection again.",
        ),
        "server_error" => (
            "The server refused the request.",
            "Look up the SQLSTATE, and the server's log at the time of the test.",
        ),
        "no_usage" => (
            "The user may use no schema.",
            "GRANT USAGE ON SCHEMA <schema> TO <user>",
        ),
        "no_select" => (
            "The user may read no table.",
            "GRANT SELECT ON ALL TABLES IN SCHEMA <schema> TO <user>",
        ),
        "is_replica" => (
            "The server is a replica, so changes cannot be followed.",
            "Register the primary to follow changes.",
        ),
        "wal_level_not_logical" => (
            "The server does not write a logical change log.",
            "Set wal_level = logical and restart the server.",
        ),
        "no_replication_right" => (
            "The user may not replicate.",
            "ALTER ROLE <user> REPLICATION (on Amazon RDS: GRANT rds_replication TO <user>)",
        ),
        "token_refused" => (
            "The catalog refused the sign-in.",
            "Check the value of the secret, and with `oauth2_client_credentials` the client, the scope and the token \
             server's address.",
        ),
        "warehouse_missing" => (
            "The catalog has no warehouse of this name.",
            "Check `warehouse`. Some catalogs need one, and others take none.",
        ),
        "catalog_forbidden" => (
            "The signed-in client may not read this catalog.",
            "Let it read the catalog's configuration, its namespaces and its tables.",
        ),
        "not_a_catalog" => (
            "The answer is not one of an Iceberg REST catalog.",
            "Check `uri`: it is the address before `/v1`. Redirects are not followed.",
        ),
        "catalog_error" => (
            "The catalog could not answer the request.",
            "Look at the catalog's log at this time.",
        ),
        "table_missing" => (
            "The catalog has no such table any more.",
            "Refresh the catalog.",
        ),
        _ => return None,
    })
}

pub(super) fn is_sqlstate(text: &str) -> bool {
    text.len() == 5
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_uppercase())
}

/// Judges what was reported about the checks `names`, in their order. A check that was not reported was not run, and
/// every check but the last one, which tells whether changes can be followed, has to pass.
///
/// # Errors
/// `400` for a check, a reason or a SQLSTATE that is none, a check told twice, and a failed check without a reason.
/// The text does not repeat what was sent.
pub fn judge(names: &[&'static str], reported: &[ReportedCheck]) -> Result<Verdict, ApiError> {
    let refused = |problem: &str| Err(field("checks", problem));
    for (at, check) in reported.iter().enumerate() {
        if !names.contains(&check.name.as_str()) {
            return refused("A name is no check of this kind of connection.");
        }
        if reported.iter().take(at).any(|c| c.name == check.name) {
            return refused("A check is told twice.");
        }
        let failed = check.result == CheckResult::Failed;
        if failed != check.reason.is_some() || (!failed && check.sqlstate.is_some()) {
            return refused("A failed check has a reason, and no other check has one.");
        }
        if check.reason.as_deref().is_some_and(|r| words(r).is_none()) {
            return refused("A reason is not known.");
        }
        if check.sqlstate.as_deref().is_some_and(|s| !is_sqlstate(s)) {
            return refused("A SQLSTATE is five capital letters or digits.");
        }
    }
    let mut failure = None;
    let checks: Vec<Value> = names
        .iter()
        .map(|name| {
            let told = reported.iter().find(|c| c.name == *name);
            let result = told.map_or(CheckResult::NotRun, |c| c.result);
            let why = told.and_then(|c| Some((c, words(c.reason.as_deref()?)?)));
            if result != CheckResult::Passed && *name != INFORMS && failure.is_none() {
                let (message, hint) = why.map_or(
                    (
                        "The test ended before every check was made.",
                        "Test the connection again.",
                    ),
                    |(_, words)| words,
                );
                failure = Some(json!({
                    "code": ErrorCode::NotReady,
                    "class": TEST_FAILED,
                    "message": message,
                    "hint": hint,
                }));
            }
            let mut shown = json!({"name": name, "result": result});
            if let (Some((check, (message, fix))), Some(shown)) = (why, shown.as_object_mut()) {
                shown.insert("reason".to_owned(), json!(check.reason));
                shown.insert("message".to_owned(), json!(message));
                shown.insert("fix".to_owned(), json!(fix));
                if let Some(state) = &check.sqlstate {
                    shown.insert("sqlstate".to_owned(), json!(state));
                }
            }
            shown
        })
        .collect();
    Ok(Verdict {
        progress: json!({
            "checked_from": "dataplane",
            "note": "A compute may have another network path.",
            "checks": checks,
        }),
        failure,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connections::check::Manifest;

    fn names() -> &'static [&'static str] {
        Manifest::of("postgres").map_or(&[], |m| m.checks)
    }

    fn passed(name: &str) -> ReportedCheck {
        ReportedCheck {
            name: name.to_owned(),
            result: CheckResult::Passed,
            reason: None,
            sqlstate: None,
        }
    }

    fn failed(name: &str, reason: &str) -> ReportedCheck {
        ReportedCheck {
            result: CheckResult::Failed,
            reason: Some(reason.to_owned()),
            ..passed(name)
        }
    }

    fn all() -> Vec<ReportedCheck> {
        names().iter().map(|name| passed(name)).collect()
    }

    #[test]
    fn every_check_passed_is_a_passed_test() -> Result<(), ApiError> {
        assert_eq!(names().last(), Some(&INFORMS));
        assert_eq!(judge(names(), &all())?.failure, None);
        Ok(())
    }

    #[test]
    fn following_changes_only_informs() -> Result<(), ApiError> {
        let mut checks = all();
        checks.pop();
        assert_eq!(judge(names(), &checks)?.failure, None);
        checks.push(failed(INFORMS, "wal_level_not_logical"));
        let verdict = judge(names(), &checks)?;
        assert_eq!(verdict.failure, None);
        assert_eq!(verdict.progress["checks"][5]["result"], "failed");
        assert_eq!(
            verdict.progress["checks"][5]["fix"],
            "Set wal_level = logical and restart the server."
        );
        Ok(())
    }

    #[test]
    fn the_first_failure_is_the_tests_and_the_rest_is_not_run() -> Result<(), ApiError> {
        let mut refusal = failed("login", "server_error");
        refusal.sqlstate = Some("53300".to_owned());
        let verdict = judge(names(), &[passed("reach"), passed("tls"), refusal])?;
        let failure = verdict.failure.unwrap_or_default();
        assert_eq!(failure["class"], TEST_FAILED);
        assert_eq!(failure["message"], "The server refused the request.");
        let checks = &verdict.progress["checks"];
        assert_eq!(checks[2]["sqlstate"], "53300");
        assert_eq!(checks[3], json!({"name": "database", "result": "not_run"}));
        Ok(())
    }

    #[test]
    fn a_report_without_checks_is_no_passed_test() -> Result<(), ApiError> {
        assert!(judge(names(), &[])?.failure.is_some());
        // One that stops early without a reason is none either.
        assert!(judge(names(), &[passed("reach")])?.failure.is_some());
        Ok(())
    }

    #[test]
    fn a_report_that_says_more_than_our_words_is_refused_without_repeating_it() {
        let mut state = failed("login", "server_error");
        state.sqlstate = Some("words-of-the-server".to_owned());
        let mut why = passed("login");
        why.reason = Some("auth_failed".to_owned());
        let mut bare = failed("login", "auth_failed");
        bare.reason = None;
        for checks in [
            vec![failed("login", "words-of-the-server")],
            vec![failed("words-of-the-server", "auth_failed")],
            vec![state],
            vec![why],
            vec![bare],
            vec![passed("login"), passed("login")],
        ] {
            let refusal = judge(names(), &checks);
            assert!(
                matches!(&refusal, Err(e) if e.code() == ErrorCode::InvalidRequest
                    && !format!("{e:?}").contains("words-of-the-server")),
                "{checks:?}: {refusal:?}"
            );
        }
    }
}
