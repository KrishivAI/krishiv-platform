// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Per-compute limits, workload profiles and the workspace's idle defaults (CM-T6).
//!
//! `computes.limits` is a jsonb object of exactly the five fields; the two byte caps wait for engine E6 and are
//! refused when set. The idle timeout is seconds or `null` (always on); a set value lies between one minute and
//! the admin's or plan's maximum. Phase 1 has workspace-level defaults per profile only (compute policies are
//! H3, phase 2).

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::ParseError;

/// An idle timeout outside the allowed range.
pub const KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE: &str =
    "KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE";
/// A limit the engine cannot enforce yet, or a malformed limits object. The class is this crate's until the
/// spec's names one (2026-12-01).
pub const KRISHIV_COMPUTE_LIMIT_INVALID: &str = "KRISHIV_COMPUTE_LIMIT_INVALID";

/// The shortest idle timeout.
pub const IDLE_MIN_SECONDS: u32 = 60;

/// `computes.profile`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Profile {
    /// SQL and BI; the `default` compute uses it.
    Sql,
    /// Notebooks.
    Notebook,
    /// Job computes.
    Batch,
    /// Pipelines (phase 3).
    Pipeline,
    /// Agents and MCP sessions.
    Agent,
}

impl Profile {
    /// Every profile.1's order.
    pub const ALL: [Self; 5] = [
        Self::Sql,
        Self::Notebook,
        Self::Batch,
        Self::Pipeline,
        Self::Agent,
    ];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sql => "sql",
            Self::Notebook => "notebook",
            Self::Batch => "batch",
            Self::Pipeline => "pipeline",
            Self::Agent => "agent",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == word)
            .ok_or_else(|| ParseError::new("profile", word))
    }

    /// The shipped idle rule. `None` for `pipeline`: its rule follows the pipeline's trigger
    /// ([`PipelineTrigger::shipped_idle`]), which the profile alone does not say. "5 min for a cluster with
    /// minimum 0" has no place here until distributed mode (engine P5).
    #[must_use]
    pub const fn shipped_idle(self) -> Option<IdleRule> {
        match self {
            Self::Sql => Some(IdleRule::After(600)),
            Self::Notebook => Some(IdleRule::After(1800)),
            Self::Batch => Some(IdleRule::AfterRun),
            Self::Pipeline => None,
            Self::Agent => Some(IdleRule::After(300)),
        }
    }
}

/// How a pipeline runs (phase 3), which decides its compute's idle rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipelineTrigger {
    /// Runs on a schedule or on demand: the compute stops after the update.
    Triggered,
    /// Runs all the time: the compute never stops by idleness.
    Continuous,
}

impl PipelineTrigger {
    /// The shipped idle rule of a pipeline's compute.
    #[must_use]
    pub const fn shipped_idle(self) -> IdleRule {
        match self {
            Self::Triggered => IdleRule::AfterRun,
            Self::Continuous => IdleRule::Never,
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// When a compute of a profile stops by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdleRule {
    /// After this many idle seconds (`idle_timeout`).
    After(u32),
    /// Right after its run (job computes, and a triggered pipeline's update); `idle_timeout` is `null`.
    AfterRun,
    /// Never by idleness (`idle_timeout` `null`: always on, or a continuous pipeline).
    Never,
}

impl IdleRule {
    /// The `computes.idle_timeout` column for this rule.
    #[must_use]
    pub const fn idle_timeout(self) -> Option<u32> {
        match self {
            Self::After(s) => Some(s),
            Self::AfterRun | Self::Never => None,
        }
    }
}

/// An idle timeout outside `[min, max]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleOutOfRange {
    /// The asked value in seconds.
    pub seconds: u32,
    /// The shortest allowed.
    pub min: u32,
    /// The longest allowed.
    pub max: u32,
}

impl IdleOutOfRange {
    /// The error class.
    #[must_use]
    pub const fn error_class(self) -> &'static str {
        KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE
    }
}

impl fmt::Display for IdleOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "idle timeout {} s is outside {} s to {} s",
            self.seconds, self.min, self.max
        )
    }
}

impl std::error::Error for IdleOutOfRange {}

/// An admin's or plan's idle maximum under the one-minute minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleMaxTooShort {
    /// The configured maximum in seconds.
    pub max: u32,
}

impl fmt::Display for IdleMaxTooShort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "idle timeout maximum {} s is under the {IDLE_MIN_SECONDS} s minimum",
            self.max
        )
    }
}

impl std::error::Error for IdleMaxTooShort {}

/// The allowed idle range: one minute to the admin's or plan's maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdleRange {
    max: u32,
}

impl IdleRange {
    /// The range up to `max` seconds (the admin's or plan's maximum).
    ///
    /// # Errors
    /// [`IdleMaxTooShort`] for a maximum under one minute, which would leave the range empty: the config
    /// reader refuses it rather than raise it without telling the admin.
    pub const fn up_to(max: u32) -> Result<Self, IdleMaxTooShort> {
        if max < IDLE_MIN_SECONDS {
            return Err(IdleMaxTooShort { max });
        }
        Ok(Self { max })
    }

    /// The longest allowed timeout.
    #[must_use]
    pub const fn max(self) -> u32 {
        self.max
    }

    /// Checks a set `idle_timeout`; `None` (always on) is not range-checked.
    ///
    /// # Errors
    /// [`IdleOutOfRange`].
    pub const fn check(self, idle_timeout: Option<u32>) -> Result<(), IdleOutOfRange> {
        match idle_timeout {
            Some(s) if s < IDLE_MIN_SECONDS || s > self.max => Err(IdleOutOfRange {
                seconds: s,
                min: IDLE_MIN_SECONDS,
                max: self.max,
            }),
            _ => Ok(()),
        }
    }
}

/// The workspace's idle default per profile. A profile without an entry uses the shipped rule.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceDefaults {
    idle: BTreeMap<Profile, u32>,
}

impl WorkspaceDefaults {
    /// Sets the default for one profile. Only profiles that idle-stop by timeout take one.
    ///
    /// # Errors
    /// [`DefaultsError::NoTimeout`] for `batch` and `pipeline`, [`DefaultsError::Range`] outside `range`.
    pub fn set_idle(
        &mut self,
        profile: Profile,
        seconds: u32,
        range: IdleRange,
    ) -> Result<(), DefaultsError> {
        if !matches!(profile.shipped_idle(), Some(IdleRule::After(_))) {
            return Err(DefaultsError::NoTimeout(profile));
        }
        range.check(Some(seconds)).map_err(DefaultsError::Range)?;
        self.idle.insert(profile, seconds);
        Ok(())
    }

    /// Removes a profile's default (back to the shipped rule).
    pub fn clear_idle(&mut self, profile: Profile) {
        self.idle.remove(&profile);
    }

    /// The idle rule a new compute of `profile` gets when the create names none. A stored default above a since
    /// lowered maximum is cut to the maximum, so a new compute is never created out of range. `None` for
    /// `pipeline`: the caller takes its trigger's rule ([`PipelineTrigger::shipped_idle`]).
    #[must_use]
    pub fn idle_for(&self, profile: Profile, range: IdleRange) -> Option<IdleRule> {
        match (self.idle.get(&profile), profile.shipped_idle()) {
            (Some(&s), _) | (None, Some(IdleRule::After(s))) => {
                Some(IdleRule::After(s.min(range.max())))
            }
            (None, other) => other,
        }
    }
}

/// Why a workspace default is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DefaultsError {
    /// The profile has no idle timeout (`batch` stops after its run, `pipeline` per its trigger).
    NoTimeout(Profile),
    /// Outside the allowed range.
    Range(IdleOutOfRange),
}

impl DefaultsError {
    /// The error class.
    #[must_use]
    pub const fn error_class(self) -> &'static str {
        KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE
    }
}

impl fmt::Display for DefaultsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoTimeout(p) => write!(f, "profile {p} has no idle timeout"),
            Self::Range(r) => r.fmt(f),
        }
    }
}

impl std::error::Error for DefaultsError {}

/// `computes.limits`. `None` = no limit of the compute's own (the engine's default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Concurrent queries (engine queue, E5).
    #[serde(default)]
    pub concurrency: Option<u32>,
    /// Memory per query in bytes.
    #[serde(default)]
    pub memory_per_query_bytes: Option<u64>,
    /// Statement time limit in seconds (E4).
    #[serde(default)]
    pub time_limit_seconds: Option<u32>,
    /// Queries that may wait for a slot; 0 lets none wait, so a query over `concurrency` is refused.
    #[serde(default)]
    pub max_queued: Option<u32>,
    /// How long a query may wait, in seconds (K2-E2: refused until it lands).
    #[serde(default)]
    pub max_queued_time_s: Option<u32>,
    /// Scan byte cap (E6: refused until it lands).
    #[serde(default)]
    pub scan_bytes: Option<u64>,
    /// Result byte cap (E6: refused until it lands).
    #[serde(default)]
    pub result_bytes: Option<u64>,
}

/// Why a limits object is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitsError {
    /// Not an object of the known fields, or a value of the wrong type.
    Malformed(String),
    /// A field set to zero.
    Zero(&'static str),
    /// A field the engine cannot enforce yet.
    NeedsEngine {
        /// The field.
        field: &'static str,
        /// The engine item it waits for.
        engine: &'static str,
    },
}

impl LimitsError {
    /// The error class.
    #[must_use]
    pub const fn error_class(&self) -> &'static str {
        KRISHIV_COMPUTE_LIMIT_INVALID
    }
}

impl fmt::Display for LimitsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(m) => write!(f, "limits: {m}"),
            Self::Zero(field) => write!(f, "limits.{field} must be positive"),
            Self::NeedsEngine { field, engine } => {
                write!(f, "limits.{field} needs engine {engine}")
            }
        }
    }
}

impl std::error::Error for LimitsError {}

impl Limits {
    /// Reads and checks the jsonb value of `computes.limits` or a `PATCH`'s `limits`.
    ///
    /// # Errors
    /// [`LimitsError`]: unknown fields, wrong types, zeros, the queue time until K2-E2 and the two byte caps until E6.
    pub fn from_json(value: &serde_json::Value) -> Result<Self, LimitsError> {
        // serde reads a struct from a sequence too; the column and the request field are objects only.
        if !value.is_object() {
            return Err(LimitsError::Malformed("expected an object".to_owned()));
        }
        let limits = Self::deserialize(value).map_err(|e| LimitsError::Malformed(e.to_string()))?;
        limits.check()?;
        Ok(limits)
    }

    /// The jsonb value stored in `computes.limits`: 0.1's five fields, `null` where unset, and a later
    /// field only where it is set: 0.1 refuses a field it does not know, so after a step back to it every
    /// compute without one still reads.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let mut value = serde_json::json!({
            "concurrency": self.concurrency,
            "memory_per_query_bytes": self.memory_per_query_bytes,
            "time_limit_seconds": self.time_limit_seconds,
            "scan_bytes": self.scan_bytes,
            "result_bytes": self.result_bytes,
        });
        for (field, set) in [
            ("max_queued", self.max_queued),
            ("max_queued_time_s", self.max_queued_time_s),
        ] {
            if let Some(set) = set {
                value[field] = set.into();
            }
        }
        value
    }

    /// The limits that may be put in force: those `confirmed` (`computes.limits_confirmed`) holds with the same
    /// value. The others were stored by 0.1, where a limit had no effect, and wait for an admin's `PATCH` that names
    /// them.
    #[must_use]
    pub fn confirmed_by(&self, confirmed: &Self) -> Self {
        fn same<T: Copy + PartialEq>(stored: Option<T>, confirmed: Option<T>) -> Option<T> {
            stored.filter(|v| confirmed == Some(*v))
        }
        Self {
            concurrency: same(self.concurrency, confirmed.concurrency),
            memory_per_query_bytes: same(
                self.memory_per_query_bytes,
                confirmed.memory_per_query_bytes,
            ),
            time_limit_seconds: same(self.time_limit_seconds, confirmed.time_limit_seconds),
            max_queued: same(self.max_queued, confirmed.max_queued),
            max_queued_time_s: same(self.max_queued_time_s, confirmed.max_queued_time_s),
            scan_bytes: same(self.scan_bytes, confirmed.scan_bytes),
            result_bytes: same(self.result_bytes, confirmed.result_bytes),
        }
    }

    /// Zeros are refused (a limit of zero would refuse every query), except `max_queued`'s: queries still run, none
    /// waits. The queue time waits for K2-E2, the byte caps for E6.
    ///
    /// # Errors
    /// The first broken field.2's order.
    pub fn check(&self) -> Result<(), LimitsError> {
        if self.concurrency == Some(0) {
            return Err(LimitsError::Zero("concurrency"));
        }
        if self.memory_per_query_bytes == Some(0) {
            return Err(LimitsError::Zero("memory_per_query_bytes"));
        }
        if self.time_limit_seconds == Some(0) {
            return Err(LimitsError::Zero("time_limit_seconds"));
        }
        if self.max_queued_time_s.is_some() {
            return Err(LimitsError::NeedsEngine {
                field: "max_queued_time_s",
                engine: "K2-E2",
            });
        }
        if self.scan_bytes.is_some() {
            return Err(LimitsError::NeedsEngine {
                field: "scan_bytes",
                engine: "E6",
            });
        }
        if self.result_bytes.is_some() {
            return Err(LimitsError::NeedsEngine {
                field: "result_bytes",
                engine: "E6",
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn profile_words_round_trip() -> TestResult {
        for p in Profile::ALL {
            assert_eq!(Profile::parse(p.as_str()), Ok(p));
            assert_eq!(p.to_string(), p.as_str());
        }
        assert!(Profile::parse("SQL").is_err());
        Ok(())
    }

    #[test]
    fn shipped_idle_rules_follow_section_8_1() -> TestResult {
        let timeout = |p: Profile| p.shipped_idle().and_then(IdleRule::idle_timeout);
        assert_eq!(timeout(Profile::Sql), Some(600));
        assert_eq!(timeout(Profile::Notebook), Some(1800));
        assert_eq!(timeout(Profile::Agent), Some(300));
        assert_eq!(Profile::Batch.shipped_idle(), Some(IdleRule::AfterRun));
        assert_eq!(Profile::Pipeline.shipped_idle(), None);
        assert_eq!(
            PipelineTrigger::Triggered.shipped_idle(),
            IdleRule::AfterRun
        );
        assert_eq!(PipelineTrigger::Continuous.shipped_idle(), IdleRule::Never);
        assert_eq!(IdleRule::AfterRun.idle_timeout(), None);
        assert_eq!(IdleRule::Never.idle_timeout(), None);
        Ok(())
    }

    #[test]
    fn idle_range_is_one_minute_to_the_maximum() -> TestResult {
        let r = IdleRange::up_to(3600)?;
        assert!(r.check(None).is_ok());
        assert!(r.check(Some(60)).is_ok());
        assert!(r.check(Some(3600)).is_ok());
        let low = r.check(Some(59)).err().ok_or("expected an error")?;
        assert_eq!(low.error_class(), KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE);
        assert_eq!(
            low.to_string(),
            "idle timeout 59 s is outside 60 s to 3600 s"
        );
        assert!(r.check(Some(3601)).is_err());
        assert_eq!(IdleRange::up_to(60)?.max(), IDLE_MIN_SECONDS);
        let empty = IdleRange::up_to(10).err().ok_or("expected an error")?;
        assert_eq!(empty, IdleMaxTooShort { max: 10 });
        assert_eq!(
            empty.to_string(),
            "idle timeout maximum 10 s is under the 60 s minimum"
        );
        Ok(())
    }

    #[test]
    fn workspace_defaults_per_profile() -> TestResult {
        let range = IdleRange::up_to(7200)?;
        let mut d = WorkspaceDefaults::default();
        assert_eq!(d.idle_for(Profile::Sql, range), Some(IdleRule::After(600)));
        d.set_idle(Profile::Sql, 900, range)?;
        assert_eq!(d.idle_for(Profile::Sql, range), Some(IdleRule::After(900)));
        assert_eq!(
            d.idle_for(Profile::Notebook, range),
            Some(IdleRule::After(1800))
        );
        // A lowered maximum cuts both the stored and the shipped default.
        let tight = IdleRange::up_to(300)?;
        assert_eq!(d.idle_for(Profile::Sql, tight), Some(IdleRule::After(300)));
        assert_eq!(
            d.idle_for(Profile::Notebook, tight),
            Some(IdleRule::After(300))
        );
        d.clear_idle(Profile::Sql);
        assert_eq!(d.idle_for(Profile::Sql, range), Some(IdleRule::After(600)));

        let no = d
            .set_idle(Profile::Batch, 600, range)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(no, DefaultsError::NoTimeout(Profile::Batch));
        assert_eq!(no.to_string(), "profile batch has no idle timeout");
        assert_eq!(no.error_class(), KRISHIV_COMPUTE_IDLE_TIMEOUT_OUT_OF_RANGE);
        assert!(d.set_idle(Profile::Pipeline, 600, range).is_err());
        let out = d
            .set_idle(Profile::Agent, 30, range)
            .err()
            .ok_or("expected an error")?;
        assert!(matches!(out, DefaultsError::Range(_)));
        assert!(out.to_string().contains("30 s"));
        assert_eq!(d.idle_for(Profile::Batch, range), Some(IdleRule::AfterRun));
        assert_eq!(d.idle_for(Profile::Pipeline, range), None);
        Ok(())
    }

    #[test]
    fn a_queue_bound_is_read_back_and_zero_lets_no_query_wait() -> TestResult {
        for bound in [0, 32] {
            let l = Limits::from_json(&json!({"concurrency": 4, "max_queued": bound}))?;
            assert_eq!(l.max_queued, Some(bound));
            assert_eq!(Limits::from_json(&l.to_json()), Ok(l));
        }
        Ok(())
    }

    /// 0.1 reads the column with unknown fields refused, so a row without a queue bound has only its five.
    #[test]
    fn a_row_without_the_later_limits_is_stored_as_0_1_stored_it() -> TestResult {
        let stored = json!({
            "concurrency": 8, "memory_per_query_bytes": null, "time_limit_seconds": 600,
            "scan_bytes": null, "result_bytes": null
        });
        assert_eq!(Limits::from_json(&stored)?.to_json(), stored);
        Ok(())
    }

    #[test]
    fn only_a_limit_confirmed_with_its_value_may_be_put_in_force() -> TestResult {
        let stored = Limits::from_json(&json!({ "concurrency": 8, "memory_per_query_bytes": 1024,
                                                "time_limit_seconds": 60, "max_queued": 0 }))?;
        assert_eq!(stored.confirmed_by(&Limits::default()), Limits::default());
        assert_eq!(stored.confirmed_by(&stored), stored);
        // 0.1 changed `concurrency` after it was confirmed, and removed a confirmed limit that `stored` lacks.
        let confirmed = Limits::from_json(&json!({ "concurrency": 4, "max_queued": 0 }))?;
        assert_eq!(
            stored.confirmed_by(&confirmed),
            Limits::from_json(&json!({ "max_queued": 0 }))?
        );
        assert_eq!(Limits::default().confirmed_by(&stored), Limits::default());
        Ok(())
    }

    #[test]
    fn limits_from_json() -> TestResult {
        assert_eq!(Limits::from_json(&json!({})), Ok(Limits::default()));
        let l = Limits::from_json(&json!({
            "concurrency": 4, "memory_per_query_bytes": 1024, "time_limit_seconds": 30,
            "scan_bytes": null, "result_bytes": null
        }))?;
        assert_eq!(l.concurrency, Some(4));
        assert_eq!(l.to_json()["time_limit_seconds"], json!(30));
        assert_eq!(l.to_json()["scan_bytes"], json!(null));
        assert_eq!(Limits::from_json(&l.to_json()), Ok(l));

        let unknown = Limits::from_json(&json!({"gpus": 1}))
            .err()
            .ok_or("expected an error")?;
        assert!(matches!(unknown, LimitsError::Malformed(_)));
        assert_eq!(unknown.error_class(), KRISHIV_COMPUTE_LIMIT_INVALID);
        assert!(unknown.to_string().starts_with("limits: "));
        assert!(Limits::from_json(&json!({"concurrency": -1})).is_err());
        assert_eq!(
            Limits::from_json(&json!([])),
            Err(LimitsError::Malformed("expected an object".into()))
        );
        assert_eq!(
            Limits::from_json(&json!({"concurrency": 0})),
            Err(LimitsError::Zero("concurrency"))
        );
        assert_eq!(
            Limits::from_json(&json!({"memory_per_query_bytes": 0})),
            Err(LimitsError::Zero("memory_per_query_bytes"))
        );
        let zero = Limits::from_json(&json!({"time_limit_seconds": 0}))
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            zero.to_string(),
            "limits.time_limit_seconds must be positive"
        );
        let wait = Limits::from_json(&json!({"max_queued_time_s": 600}))
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            wait.to_string(),
            "limits.max_queued_time_s needs engine K2-E2"
        );
        let scan = Limits::from_json(&json!({"scan_bytes": 10}))
            .err()
            .ok_or("expected an error")?;
        assert_eq!(scan.to_string(), "limits.scan_bytes needs engine E6");
        assert_eq!(
            Limits::from_json(&json!({"result_bytes": 10})),
            Err(LimitsError::NeedsEngine {
                field: "result_bytes",
                engine: "E6"
            })
        );
        Ok(())
    }
}
