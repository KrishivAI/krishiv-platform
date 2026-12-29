// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Why a query failed (OP-1 piece 6): the rules that turn the facts of a failed or cancelled end into a cause, an
//! owner, an action and a retry answer.
//!
//! Rules only, no model. A rule is a row of [`RULES`]: the error classes or cancel reasons it covers, an optional
//! condition on the other facts, and the four fields. The first that matches wins, so the specific ones stand first.
//! An end no rule covers is answered [`Cause::Unknown`] (rule `unknown`), not a guess; a rule whose condition panics
//! is answered `unknown` with the rule `rule_failed`, and the queue goes on.
//!
//! [`Facts`] are the numbers and fixed words a rule reads, never content. They are stored with the answer, so the
//! answer does not change when the compute is resized or its events are deleted, and a later [`RULES_VERSION`] can be
//! applied to the stored facts again.
//!
//! **`run_again` is `safe` only for a statement that only reads**: for a write the first attempt may have written,
//! and where the statement class is not known yet the answer is `unknown` too.

use serde::{Deserialize, Serialize};

/// The version of [`RULES`]. Raised whenever a rule is added, removed or changes its answer.
pub const RULES_VERSION: i32 = 1;

/// The rule name of an end no rule covers.
pub const RULE_UNKNOWN: &str = "unknown";
/// The rule name of an end whose matching rule failed.
pub const RULE_FAILED: &str = "rule_failed";

/// A member's peak memory at or above this share of the member's memory counts as having run out of it.
const MEMORY_FULL_PERCENT: i64 = 90;

/// What made the query end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// The statement is wrong: syntax, types, an unsupported form or a limit it exceeds.
    QueryError,
    /// The data does not fit the statement: a divide by zero, a bad cast, a malformed record.
    DataError,
    /// The person or agent may not read or write what the statement names.
    Permission,
    /// A table, view, column, function or path the statement names does not exist.
    NotFound,
    /// The query needed more memory than the compute's member has.
    OutOfMemory,
    /// The query ran past its time limit.
    TimeLimit,
    /// A person cancelled it.
    CancelledByPerson,
    /// A budget that stops queries was used up.
    Budget,
    /// The compute was stopped while the query ran.
    ComputeStopped,
    /// The compute's member was lost while the query ran.
    ComputeLost,
    /// Reading or writing storage failed.
    Storage,
    /// The network between the parts failed, or the client went away.
    Network,
    /// The platform failed.
    PlatformFault,
    /// The engine failed (an internal error).
    EngineFault,
    /// No rule covers it.
    Unknown,
}

impl Cause {
    /// The stored word (`query_diagnoses.cause`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryError => "query_error",
            Self::DataError => "data_error",
            Self::Permission => "permission",
            Self::NotFound => "not_found",
            Self::OutOfMemory => "out_of_memory",
            Self::TimeLimit => "time_limit",
            Self::CancelledByPerson => "cancelled_by_person",
            Self::Budget => "budget",
            Self::ComputeStopped => "compute_stopped",
            Self::ComputeLost => "compute_lost",
            Self::Storage => "storage",
            Self::Network => "network",
            Self::PlatformFault => "platform_fault",
            Self::EngineFault => "engine_fault",
            Self::Unknown => "unknown",
        }
    }
}

/// Whose problem it is, whoever reads: `author` is the person or agent that ran the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    /// The person or agent that ran the query.
    Author,
    /// The workspace's or organization's admin.
    Admin,
    /// The platform's operators.
    Platform,
    /// Not known.
    Unknown,
}

/// What to do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Change the statement.
    FixQuery,
    /// Change the data.
    FixData,
    /// Ask for access to what the statement names.
    AskForAccess,
    /// Run it on a compute with more memory.
    UseLargerCompute,
    /// Raise the limit it hit.
    RaiseLimit,
    /// Run it again as it is.
    RunAgain,
    /// Report it, with the support id.
    Report,
    /// Nothing.
    None,
}

/// Whether running it again as it is can work, and is harmless.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Retry {
    /// Yes: it only reads.
    Safe,
    /// Only after the action.
    AfterChange,
    /// No.
    No,
    /// Not known: it may have written, or what it does is not known yet.
    Unknown,
}

/// How a query ended (`query_history.state`), of the ends that get a diagnosis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndState {
    /// It failed.
    Failed,
    /// It was cancelled.
    Cancelled,
}

impl EndState {
    /// The state of a history row's `state`, `None` for `finished` (no diagnosis) or another word.
    #[must_use]
    pub fn parse(state: &str) -> Option<Self> {
        match state {
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            _ => None,
        }
    }
}

/// Who wrote the end (`query_history.ended_by`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndedBy {
    /// The engine's own end event.
    Engine,
    /// The platform (the compute or its member went away first).
    Platform,
}

/// The facts a rule reads: numbers and fixed words from the history row, the compute's member at the time and the
/// compute's events from 2 minutes before the end to 2 minutes after. Stored as `query_diagnoses.facts`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Facts {
    /// The end's state; `None` only in facts that are not of a failed or cancelled end.
    pub state: Option<EndState>,
    /// The error class of a failed end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_class: Option<String>,
    /// The engine's cancel reason (`user`, `timeout`, `admin`, `quota`, `drain`, `client_gone`, `scan_limit`,
    /// `result_limit`), or the platform's own: `budget`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_reason: Option<String>,
    /// Who wrote the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<EndedBy>,
    /// The statement class (`READ`, `WRITE`, `DDL`, `SESSION`, `ADMIN`), null until the engine's first event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_class: Option<String>,
    /// The query's peak memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_memory_bytes: Option<i64>,
    /// What it spilled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spill_bytes: Option<i64>,
    /// Its wall time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_ns: Option<i64>,
    /// The memory of the compute's member at the time (from its running interval, not from the compute, which may
    /// have been resized since).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_memory_bytes: Option<i64>,
    /// Whether the person who cancelled it ran it; who it was is in the audit trail only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancelled_by_author: Option<bool>,
    /// The reasons of the compute's events around the end (`CrashLoop`, `IdleStop`, ...), oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<String>,
}

impl Facts {
    fn is_read_only(&self) -> Option<bool> {
        self.statement_class
            .as_deref()
            .map(|c| c.eq_ignore_ascii_case("read"))
    }

    fn spilled(&self) -> bool {
        self.spill_bytes.is_some_and(|b| b > 0)
    }

    fn memory_full(&self) -> bool {
        match (self.peak_memory_bytes, self.member_memory_bytes) {
            (Some(peak), Some(member)) if member > 0 => {
                i128::from(peak) * 100 >= i128::from(member) * i128::from(MEMORY_FULL_PERCENT)
            }
            _ => false,
        }
    }

    fn event(&self, reason: &str) -> bool {
        self.events.iter().any(|e| e == reason)
    }
}

/// The answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Diagnosis {
    /// What made it end.
    pub cause: Cause,
    /// Whose problem it is.
    pub owner: Owner,
    /// What to do.
    pub action: Action,
    /// Whether running it again is safe.
    pub retry: Retry,
    /// The rule that matched, [`RULE_UNKNOWN`] or [`RULE_FAILED`].
    pub rule: &'static str,
    /// [`RULES_VERSION`].
    pub rules_version: i32,
}

/// An error class a rule covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassMatch {
    /// This class.
    Exact(&'static str),
    /// Every class that starts with this.
    Prefix(&'static str),
    /// Every class that ends with this.
    Suffix(&'static str),
}

impl ClassMatch {
    /// Whether `class` is covered.
    #[must_use]
    pub fn matches(self, class: &str) -> bool {
        match self {
            Self::Exact(c) => class == c,
            Self::Prefix(p) => class.starts_with(p),
            Self::Suffix(s) => class.ends_with(s),
        }
    }
}

/// The retry answer of a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryRule {
    /// Always this.
    Fixed(Retry),
    /// `safe` for a statement that only reads, `unknown` for any other or one not known yet.
    IfReadOnly,
}

/// What a rule covers.
#[derive(Debug, Clone, Copy)]
pub enum Covers {
    /// Failed ends with one of these error classes.
    Classes(&'static [ClassMatch]),
    /// Cancelled ends with one of these cancel reasons.
    CancelReasons(&'static [&'static str]),
    /// Failed or cancelled ends whose condition holds, whatever the class or reason.
    Any,
}

/// One rule.
#[derive(Debug, Clone, Copy)]
pub struct Rule {
    /// Its name, stored as `query_diagnoses.rule`.
    pub name: &'static str,
    /// What it covers.
    pub covers: Covers,
    /// A further condition on the facts, if any.
    pub when: Option<fn(&Facts) -> bool>,
    /// The cause.
    pub cause: Cause,
    /// The owner.
    pub owner: Owner,
    /// The action.
    pub action: Action,
    /// The retry answer.
    pub retry: RetryRule,
}

impl Rule {
    fn covers(&self, f: &Facts) -> bool {
        match self.covers {
            Covers::Classes(classes) => {
                f.state == Some(EndState::Failed)
                    && f.error_class
                        .as_deref()
                        .is_some_and(|c| classes.iter().any(|m| m.matches(c)))
            }
            Covers::CancelReasons(reasons) => {
                f.state == Some(EndState::Cancelled)
                    && f.cancel_reason
                        .as_deref()
                        .is_some_and(|r| reasons.contains(&r))
            }
            Covers::Any => f.state.is_some(),
        }
    }

    fn answer(&self, f: &Facts) -> Diagnosis {
        let retry = match self.retry {
            RetryRule::Fixed(r) => r,
            RetryRule::IfReadOnly => match f.is_read_only() {
                Some(true) => Retry::Safe,
                Some(false) | None => Retry::Unknown,
            },
        };
        Diagnosis {
            cause: self.cause,
            owner: self.owner,
            action: self.action,
            retry,
            rule: self.name,
            rules_version: RULES_VERSION,
        }
    }
}

const fn rule(
    name: &'static str,
    covers: Covers,
    when: Option<fn(&Facts) -> bool>,
    (cause, owner, action, retry): (Cause, Owner, Action, RetryRule),
) -> Rule {
    Rule {
        name,
        covers,
        when,
        cause,
        owner,
        action,
        retry,
    }
}

const AFTER: RetryRule = RetryRule::Fixed(Retry::AfterChange);
const IF_READ: RetryRule = RetryRule::IfReadOnly;

/// The platform's end of a query whose compute member went away (`statement_history`, the collector's sweep).
pub const KRISHIV_COMPUTE_MEMBER_LOST: &str = "KRISHIV_COMPUTE_MEMBER_LOST";
/// The platform's end of a query whose compute was stopped.
pub const KRISHIV_COMPUTE_STOPPED: &str = "KRISHIV_COMPUTE_STOPPED";
/// A statement whose error the platform did not get.
pub const KRISHIV_STATEMENT_ERROR_LOST: &str = "KRISHIV_STATEMENT_ERROR_LOST";

const OUT_OF_MEMORY: &[ClassMatch] = &[
    ClassMatch::Exact("KRISHIV_QUERY_ABORTED_OUT_OF_MEMORY"),
    ClassMatch::Exact("KRISHIV_JOIN_PARTITION_TOO_LARGE"),
    ClassMatch::Exact("UNABLE_TO_ACQUIRE_MEMORY"),
    ClassMatch::Exact("INTERNAL_ERROR_MEMORY"),
    ClassMatch::Suffix("_OUT_OF_MEMORY"),
];
const MEMBER_LOST: &[ClassMatch] = &[ClassMatch::Exact(KRISHIV_COMPUTE_MEMBER_LOST)];
const STORAGE: &[ClassMatch] = &[
    ClassMatch::Exact("KRISHIV_OBJECT_STORE_REQUEST_FAILED"),
    ClassMatch::Exact("KRISHIV_SPILL_IO_ERROR"),
    ClassMatch::Exact("KRISHIV_SPILL_FILE_CORRUPT"),
    ClassMatch::Exact("INTERNAL_ERROR_STORAGE"),
    ClassMatch::Exact("FAILED_READ_FILE"),
];
const NETWORK: &[ClassMatch] = &[
    ClassMatch::Exact("INTERNAL_ERROR_NETWORK"),
    ClassMatch::Exact("INTERNAL_ERROR_SHUFFLE"),
    ClassMatch::Exact("STREAMING_SHUFFLE_WRITER_CONNECTION_TIMEOUT"),
];

fn memory_full(f: &Facts) -> bool {
    f.memory_full()
}
fn spilled(f: &Facts) -> bool {
    f.spilled()
}
/// Whether the end itself says nothing the events could contradict: the platform wrote it (the compute went away
/// first), or it carries no class and no reason. An engine end with a class no rule lists stays `unknown`: the
/// query failed on its own, and a crash loop at the same time does not make running it again safe.
fn end_says_nothing(f: &Facts) -> bool {
    f.ended_by == Some(EndedBy::Platform) || (f.error_class.is_none() && f.cancel_reason.is_none())
}
fn crash_loop(f: &Facts) -> bool {
    end_says_nothing(f) && f.event("CrashLoop")
}
fn idle_stop(f: &Facts) -> bool {
    end_says_nothing(f) && f.event("IdleStop")
}
fn by_author(f: &Facts) -> bool {
    f.cancelled_by_author == Some(true)
}

/// The rules, first match wins.
pub const RULES: &[Rule] = &[
    // The compute went away under the query: memory first (the member was full), then the member, then the stop.
    rule(
        "member_lost.memory_full",
        Covers::Classes(MEMBER_LOST),
        Some(memory_full),
        (
            Cause::OutOfMemory,
            Owner::Author,
            Action::UseLargerCompute,
            AFTER,
        ),
    ),
    rule(
        "member_lost",
        Covers::Classes(MEMBER_LOST),
        None,
        (
            Cause::ComputeLost,
            Owner::Platform,
            Action::RunAgain,
            IF_READ,
        ),
    ),
    rule(
        "compute_stopped",
        Covers::Classes(&[ClassMatch::Exact(KRISHIV_COMPUTE_STOPPED)]),
        None,
        (
            Cause::ComputeStopped,
            Owner::Admin,
            Action::RunAgain,
            IF_READ,
        ),
    ),
    rule(
        "error_lost",
        Covers::Classes(&[ClassMatch::Exact(KRISHIV_STATEMENT_ERROR_LOST)]),
        None,
        (
            Cause::PlatformFault,
            Owner::Platform,
            Action::Report,
            RetryRule::Fixed(Retry::Unknown),
        ),
    ),
    // Memory and limits.
    rule(
        "spill.cap",
        Covers::Classes(&[ClassMatch::Exact("KRISHIV_SPILL_CAP_EXCEEDED")]),
        None,
        (Cause::OutOfMemory, Owner::Admin, Action::RaiseLimit, AFTER),
    ),
    rule(
        "oom.spilled",
        Covers::Classes(OUT_OF_MEMORY),
        Some(spilled),
        (
            Cause::OutOfMemory,
            Owner::Author,
            Action::UseLargerCompute,
            AFTER,
        ),
    ),
    rule(
        "oom",
        Covers::Classes(OUT_OF_MEMORY),
        None,
        (
            Cause::OutOfMemory,
            Owner::Author,
            Action::UseLargerCompute,
            AFTER,
        ),
    ),
    rule(
        "time_limit",
        Covers::Classes(&[
            ClassMatch::Exact("KRISHIV_QUERY_TIMEOUT"),
            ClassMatch::Exact("KRISHIV_FLIGHT_SQL_METADATA_TIMEOUT"),
        ]),
        None,
        (Cause::TimeLimit, Owner::Author, Action::RaiseLimit, AFTER),
    ),
    rule(
        "quota",
        Covers::Classes(&[ClassMatch::Exact("KRISHIV_RESOURCE_GROUP_QUOTA_EXHAUSTED")]),
        None,
        (Cause::QueryError, Owner::Admin, Action::RaiseLimit, AFTER),
    ),
    rule(
        "query_limit",
        Covers::Classes(&[
            ClassMatch::Exact("KRISHIV_QUERY_SCAN_LIMIT"),
            ClassMatch::Exact("KRISHIV_QUERY_RESULT_LIMIT"),
        ]),
        None,
        (Cause::QueryError, Owner::Author, Action::FixQuery, AFTER),
    ),
    rule(
        "killed",
        Covers::Classes(&[
            ClassMatch::Exact("KRISHIV_QUERY_KILLED"),
            ClassMatch::Exact("OPERATION_CANCELED"),
            ClassMatch::Exact("SPARK_JOB_CANCELLED"),
        ]),
        None,
        (
            Cause::CancelledByPerson,
            Owner::Admin,
            Action::None,
            IF_READ,
        ),
    ),
    rule(
        "permission",
        Covers::Classes(&[
            ClassMatch::Exact("KRISHIV_INSUFFICIENT_PERMISSIONS"),
            ClassMatch::Exact("KRISHIV_AUTH_IMPERSONATION_DENIED"),
            ClassMatch::Exact("INSUFFICIENT_PERMISSIONS"),
        ]),
        None,
        (
            Cause::Permission,
            Owner::Author,
            Action::AskForAccess,
            AFTER,
        ),
    ),
    rule(
        "storage",
        Covers::Classes(STORAGE),
        None,
        (Cause::Storage, Owner::Platform, Action::RunAgain, IF_READ),
    ),
    rule(
        "network",
        Covers::Classes(NETWORK),
        None,
        (Cause::Network, Owner::Platform, Action::RunAgain, IF_READ),
    ),
    // Before `_NOT_FOUND`: an internal error that names a missing part is the engine's.
    rule(
        "engine.internal",
        Covers::Classes(&[
            ClassMatch::Prefix("INTERNAL_ERROR"),
            ClassMatch::Exact("STDS_INTERNAL_ERROR"),
        ]),
        None,
        (
            Cause::EngineFault,
            Owner::Platform,
            Action::Report,
            RetryRule::Fixed(Retry::Unknown),
        ),
    ),
    rule(
        "not_found",
        Covers::Classes(&[ClassMatch::Suffix("_NOT_FOUND")]),
        None,
        (Cause::NotFound, Owner::Author, Action::FixQuery, AFTER),
    ),
    rule(
        "data",
        Covers::Classes(&[
            ClassMatch::Exact("DIVIDE_BY_ZERO"),
            ClassMatch::Exact("INTERVAL_DIVIDED_BY_ZERO"),
            ClassMatch::Exact("ARITHMETIC_OVERFLOW"),
            ClassMatch::Exact("NUMERIC_VALUE_OUT_OF_RANGE"),
            ClassMatch::Exact("DATETIME_OVERFLOW"),
            ClassMatch::Exact("DUPLICATED_MAP_KEY"),
            ClassMatch::Exact("MALFORMED_RECORD_IN_PARSING"),
            ClassMatch::Exact("NOT_NULL_ASSERT_VIOLATION"),
            ClassMatch::Prefix("CAST_"),
            ClassMatch::Prefix("CANNOT_PARSE_"),
            ClassMatch::Prefix("INVALID_ARRAY_INDEX"),
        ]),
        None,
        (Cause::DataError, Owner::Author, Action::FixData, AFTER),
    ),
    rule(
        "query",
        Covers::Classes(&[
            ClassMatch::Exact("PARSE_SYNTAX_ERROR"),
            ClassMatch::Prefix("UNRESOLVED_"),
            ClassMatch::Prefix("DATATYPE_MISMATCH"),
            ClassMatch::Prefix("AMBIGUOUS_"),
            ClassMatch::Prefix("UNSUPPORTED_"),
            ClassMatch::Exact("KRISHIV_STATEMENT_READ_ONLY"),
        ]),
        None,
        (Cause::QueryError, Owner::Author, Action::FixQuery, AFTER),
    ),
    // Cancelled ends, by the engine's reason.
    rule(
        "cancel.timeout",
        Covers::CancelReasons(&["timeout"]),
        None,
        (Cause::TimeLimit, Owner::Author, Action::RaiseLimit, AFTER),
    ),
    rule(
        "cancel.limit",
        Covers::CancelReasons(&["scan_limit", "result_limit"]),
        None,
        (Cause::QueryError, Owner::Author, Action::FixQuery, AFTER),
    ),
    rule(
        "cancel.quota",
        Covers::CancelReasons(&["quota"]),
        None,
        (Cause::QueryError, Owner::Admin, Action::RaiseLimit, AFTER),
    ),
    // Run again, it would be stopped again while the budget is over.
    rule(
        "cancel.budget",
        Covers::CancelReasons(&["budget"]),
        None,
        (Cause::Budget, Owner::Admin, Action::RaiseLimit, AFTER),
    ),
    rule(
        "cancel.user.author",
        Covers::CancelReasons(&["user"]),
        Some(by_author),
        (
            Cause::CancelledByPerson,
            Owner::Author,
            Action::None,
            IF_READ,
        ),
    ),
    rule(
        "cancel.person",
        Covers::CancelReasons(&["user", "admin"]),
        None,
        (
            Cause::CancelledByPerson,
            Owner::Admin,
            Action::None,
            IF_READ,
        ),
    ),
    rule(
        "cancel.drain",
        Covers::CancelReasons(&["drain"]),
        None,
        (
            Cause::ComputeStopped,
            Owner::Platform,
            Action::RunAgain,
            IF_READ,
        ),
    ),
    rule(
        "cancel.client_gone",
        Covers::CancelReasons(&["client_gone"]),
        None,
        (Cause::Network, Owner::Author, Action::RunAgain, IF_READ),
    ),
    // The end says nothing (the platform wrote it, or no class and no reason): the compute's events around it.
    rule(
        "events.crash_loop",
        Covers::Any,
        Some(crash_loop),
        (
            Cause::ComputeLost,
            Owner::Platform,
            Action::RunAgain,
            IF_READ,
        ),
    ),
    rule(
        "events.idle_stop",
        Covers::Any,
        Some(idle_stop),
        (
            Cause::ComputeStopped,
            Owner::Admin,
            Action::RunAgain,
            IF_READ,
        ),
    ),
];

/// The answer of an end no rule covers, or whose rule failed (`rule`).
const fn unknown(rule: &'static str) -> Diagnosis {
    Diagnosis {
        cause: Cause::Unknown,
        owner: Owner::Unknown,
        action: Action::Report,
        retry: Retry::Unknown,
        rule,
        rules_version: RULES_VERSION,
    }
}

/// Applies [`RULES`] to `facts`: the first rule that covers them and whose condition holds. A condition that panics
/// answers `unknown` with [`RULE_FAILED`] and the failing rule's name, so the caller can log it and store the answer.
#[must_use]
pub fn diagnose(facts: &Facts) -> (Diagnosis, Option<&'static str>) {
    diagnose_with(RULES, facts)
}

fn diagnose_with(rules: &[Rule], facts: &Facts) -> (Diagnosis, Option<&'static str>) {
    for r in rules {
        if !r.covers(facts) {
            continue;
        }
        let holds = match r.when {
            None => true,
            Some(when) => match std::panic::catch_unwind(|| when(facts)) {
                Ok(holds) => holds,
                Err(_) => return (unknown(RULE_FAILED), Some(r.name)),
            },
        };
        if holds {
            return (r.answer(facts), None);
        }
    }
    (unknown(RULE_UNKNOWN), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(class: &str) -> Facts {
        Facts {
            state: Some(EndState::Failed),
            error_class: Some(class.to_owned()),
            ended_by: Some(EndedBy::Engine),
            statement_class: Some("READ".to_owned()),
            ..Facts::default()
        }
    }

    fn cancelled(reason: &str) -> Facts {
        Facts {
            state: Some(EndState::Cancelled),
            cancel_reason: Some(reason.to_owned()),
            ended_by: Some(EndedBy::Engine),
            statement_class: Some("READ".to_owned()),
            ..Facts::default()
        }
    }

    fn answer(f: &Facts) -> Diagnosis {
        let (d, failed_rule) = diagnose(f);
        assert_eq!(failed_rule, None);
        d
    }

    #[test]
    fn rule_names_are_unique_and_none_is_reserved() {
        let mut names: Vec<_> = RULES.iter().map(|r| r.name).collect();
        names.sort_unstable();
        let len = names.len();
        names.dedup();
        assert_eq!(names.len(), len);
        assert!(!names.contains(&RULE_UNKNOWN) && !names.contains(&RULE_FAILED));
    }

    #[test]
    fn every_cause_word_is_one_the_table_allows() {
        // The `query_diagnoses.cause` CHECK (migration `budget_stops`).
        let allowed = [
            "query_error",
            "data_error",
            "permission",
            "not_found",
            "out_of_memory",
            "time_limit",
            "cancelled_by_person",
            "budget",
            "compute_stopped",
            "compute_lost",
            "storage",
            "network",
            "platform_fault",
            "engine_fault",
            "unknown",
        ];
        for r in RULES {
            assert!(allowed.contains(&r.cause.as_str()), "{}", r.name);
            assert_eq!(
                serde_json::to_value(r.cause).ok(),
                Some(serde_json::Value::from(r.cause.as_str()))
            );
        }
    }

    #[test]
    fn golden_cases() {
        let mut oom = failed("SPILL_OUT_OF_MEMORY");
        oom.spill_bytes = Some(1 << 30);
        let cases = [
            (
                oom,
                "oom.spilled",
                Cause::OutOfMemory,
                Action::UseLargerCompute,
                Retry::AfterChange,
            ),
            (
                failed("UNABLE_TO_ACQUIRE_MEMORY"),
                "oom",
                Cause::OutOfMemory,
                Action::UseLargerCompute,
                Retry::AfterChange,
            ),
            (
                failed("TABLE_OR_VIEW_NOT_FOUND"),
                "not_found",
                Cause::NotFound,
                Action::FixQuery,
                Retry::AfterChange,
            ),
            (
                failed("KRISHIV_INSUFFICIENT_PERMISSIONS"),
                "permission",
                Cause::Permission,
                Action::AskForAccess,
                Retry::AfterChange,
            ),
            (
                failed("DIVIDE_BY_ZERO"),
                "data",
                Cause::DataError,
                Action::FixData,
                Retry::AfterChange,
            ),
            (
                failed("CAST_INVALID_INPUT"),
                "data",
                Cause::DataError,
                Action::FixData,
                Retry::AfterChange,
            ),
            (
                failed(KRISHIV_COMPUTE_STOPPED),
                "compute_stopped",
                Cause::ComputeStopped,
                Action::RunAgain,
                Retry::Safe,
            ),
            (
                failed(KRISHIV_COMPUTE_MEMBER_LOST),
                "member_lost",
                Cause::ComputeLost,
                Action::RunAgain,
                Retry::Safe,
            ),
            (
                failed("KRISHIV_QUERY_TIMEOUT"),
                "time_limit",
                Cause::TimeLimit,
                Action::RaiseLimit,
                Retry::AfterChange,
            ),
            (
                cancelled("timeout"),
                "cancel.timeout",
                Cause::TimeLimit,
                Action::RaiseLimit,
                Retry::AfterChange,
            ),
            (
                cancelled("budget"),
                "cancel.budget",
                Cause::Budget,
                Action::RaiseLimit,
                Retry::AfterChange,
            ),
            (
                failed("INTERNAL_ERROR_ATTRIBUTE_NOT_FOUND"),
                "engine.internal",
                Cause::EngineFault,
                Action::Report,
                Retry::Unknown,
            ),
            (
                failed("KRISHIV_OBJECT_STORE_REQUEST_FAILED"),
                "storage",
                Cause::Storage,
                Action::RunAgain,
                Retry::Safe,
            ),
            (
                failed("PARSE_SYNTAX_ERROR"),
                "query",
                Cause::QueryError,
                Action::FixQuery,
                Retry::AfterChange,
            ),
            (
                cancelled("client_gone"),
                "cancel.client_gone",
                Cause::Network,
                Action::RunAgain,
                Retry::Safe,
            ),
            (
                cancelled("drain"),
                "cancel.drain",
                Cause::ComputeStopped,
                Action::RunAgain,
                Retry::Safe,
            ),
        ];
        for (facts, rule, cause, action, retry) in cases {
            let d = answer(&facts);
            assert_eq!(
                (d.rule, d.cause, d.action, d.retry),
                (rule, cause, action, retry),
                "{facts:?}"
            );
            assert_eq!(d.rules_version, RULES_VERSION);
        }
    }

    #[test]
    fn member_lost_with_a_full_member_is_out_of_memory() {
        let mut f = failed(KRISHIV_COMPUTE_MEMBER_LOST);
        f.ended_by = Some(EndedBy::Platform);
        f.member_memory_bytes = Some(8 << 30);
        f.peak_memory_bytes = Some(7_800_000_000);
        let d = answer(&f);
        assert_eq!(
            (d.rule, d.cause, d.owner),
            ("member_lost.memory_full", Cause::OutOfMemory, Owner::Author)
        );
        f.peak_memory_bytes = Some(1 << 30);
        assert_eq!(answer(&f).rule, "member_lost");
        // No member size at the time: not counted as full.
        f.peak_memory_bytes = Some(i64::MAX);
        f.member_memory_bytes = None;
        assert_eq!(answer(&f).rule, "member_lost");
        f.member_memory_bytes = Some(0);
        assert_eq!(answer(&f).rule, "member_lost");
    }

    #[test]
    fn run_again_is_safe_only_for_a_read() {
        let mut f = failed(KRISHIV_COMPUTE_STOPPED);
        assert_eq!(answer(&f).retry, Retry::Safe);
        f.statement_class = Some("read".to_owned());
        assert_eq!(answer(&f).retry, Retry::Safe);
        for class in ["WRITE", "DDL", "SESSION", "ADMIN"] {
            f.statement_class = Some(class.to_owned());
            assert_eq!(answer(&f).retry, Retry::Unknown, "{class}");
        }
        f.statement_class = None;
        assert_eq!(answer(&f).retry, Retry::Unknown);
    }

    #[test]
    fn a_person_cancelling_says_only_whether_it_was_the_author() {
        let mut f = cancelled("user");
        assert_eq!(
            (answer(&f).rule, answer(&f).owner),
            ("cancel.person", Owner::Admin)
        );
        f.cancelled_by_author = Some(true);
        assert_eq!(
            (answer(&f).rule, answer(&f).owner),
            ("cancel.user.author", Owner::Author)
        );
        let admin = cancelled("admin");
        assert_eq!(answer(&admin).cause, Cause::CancelledByPerson);
    }

    #[test]
    fn events_answer_when_the_end_says_nothing() {
        let mut f = failed("SOME_CLASS_NO_RULE_KNOWS");
        assert_eq!(answer(&f), unknown(RULE_UNKNOWN));
        // An engine end with a class no rule lists: the events do not override it.
        f.events = vec!["MemberCreated".to_owned(), "CrashLoop".to_owned()];
        assert_eq!(answer(&f), unknown(RULE_UNKNOWN));
        let mut reason = cancelled("something_new");
        reason.events = vec!["IdleStop".to_owned()];
        assert_eq!(answer(&reason), unknown(RULE_UNKNOWN));
        // The platform wrote the end: the events answer.
        f.ended_by = Some(EndedBy::Platform);
        assert_eq!(answer(&f).rule, "events.crash_loop");
        f.events = vec!["IdleStop".to_owned()];
        assert_eq!(answer(&f).cause, Cause::ComputeStopped);
        // No class and no reason: the events answer, whoever wrote the end.
        let mut bare = failed("X");
        bare.error_class = None;
        bare.events = vec!["CrashLoop".to_owned()];
        assert_eq!(answer(&bare).rule, "events.crash_loop");
        bare.ended_by = None;
        assert_eq!(answer(&bare).rule, "events.crash_loop");
        // A class rule still wins over the events.
        let mut g = failed("DIVIDE_BY_ZERO");
        g.events = vec!["CrashLoop".to_owned()];
        assert_eq!(answer(&g).rule, "data");
    }

    #[test]
    fn unknown_is_a_real_answer() {
        assert_eq!(answer(&cancelled("something_new")).rule, RULE_UNKNOWN);
        let mut no_class = failed("X");
        no_class.error_class = None;
        assert_eq!(answer(&no_class), unknown(RULE_UNKNOWN));
        // A finished end is never covered.
        assert_eq!(answer(&Facts::default()), unknown(RULE_UNKNOWN));
        // A class match never covers a cancelled end, nor a reason a failed one.
        let mut c = cancelled("timeout");
        c.state = Some(EndState::Failed);
        assert_eq!(answer(&c).rule, RULE_UNKNOWN);
        assert_eq!(EndState::parse("failed"), Some(EndState::Failed));
        assert_eq!(EndState::parse("cancelled"), Some(EndState::Cancelled));
        assert_eq!(EndState::parse("finished"), None);
    }

    #[test]
    fn a_failing_rule_answers_rule_failed_and_names_itself() {
        #[expect(clippy::panic, reason = "the test's rule fails on purpose")]
        fn boom(_: &Facts) -> bool {
            panic!("a broken rule")
        }
        let rules = [rule(
            "boom",
            Covers::Any,
            Some(boom),
            (Cause::QueryError, Owner::Author, Action::FixQuery, AFTER),
        )];
        let (d, name) = diagnose_with(&rules, &failed("X"));
        assert_eq!((d, name), (unknown(RULE_FAILED), Some("boom")));
    }

    #[test]
    fn facts_round_trip_and_keep_only_what_is_set() {
        let mut f = failed("DIVIDE_BY_ZERO");
        f.wall_ns = Some(5);
        f.events = vec!["IdleStop".to_owned()];
        let v = serde_json::to_value(&f).unwrap_or_default();
        assert_eq!(
            v,
            serde_json::json!({"state": "failed", "error_class": "DIVIDE_BY_ZERO", "ended_by": "engine",
                               "statement_class": "READ", "wall_ns": 5, "events": ["IdleStop"]})
        );
        assert_eq!(serde_json::from_value::<Facts>(v).ok(), Some(f));
    }
}
