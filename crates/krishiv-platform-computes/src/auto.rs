// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Auto mode, first step (T8 K2.4): which of a compute's fields Auto may move, within which bounds, and the values in
//! effect. Everything that acts on an idle timeout or a `concurrency` takes it from [`Auto::idle_timeout`] and
//! [`Auto::limits`], never from the compute's own columns.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ParseError;
use crate::settings::{IDLE_MIN_SECONDS, IdleOutOfRange, IdleRange, Limits};

/// `computes.mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// Auto moves the fields that no one pinned.
    Auto,
    /// Every field is as stored.
    #[default]
    Fixed,
}

impl Mode {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Fixed => "fixed",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        [Self::Auto, Self::Fixed]
            .into_iter()
            .find(|m| m.as_str() == word)
            .ok_or_else(|| ParseError::new("mode", word))
    }
}

/// A field that Auto may move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Knob {
    /// `idle_timeout`.
    IdleTimeout,
    /// `limits.concurrency`.
    Concurrency,
}

impl Knob {
    /// Both, in the order of an answer.
    pub const ALL: [Self; 2] = [Self::IdleTimeout, Self::Concurrency];

    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleTimeout => "idle_timeout",
            Self::Concurrency => "concurrency",
        }
    }

    /// Parses the stored word.
    ///
    /// # Errors
    /// An unknown word.
    pub fn parse(word: &str) -> Result<Self, ParseError> {
        Self::ALL
            .into_iter()
            .find(|k| k.as_str() == word)
            .ok_or_else(|| ParseError::new("pinned", word))
    }
}

/// `computes.auto_bounds`: what Auto's values stay within.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bounds {
    /// `None` is the shortest timeout there is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_min_s: Option<u32>,
    /// `None` is the compute's own timeout: Auto then only shortens it, so it never costs more than was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_max_s: Option<u32>,
    /// `None` is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_min: Option<u32>,
    /// `None` is no bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency_max: Option<u32>,
}

/// Why bounds are refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundsError {
    /// Not an object of the known fields, or a value of the wrong type.
    Malformed(String),
    /// A `concurrency` bound of zero.
    Zero(&'static str),
    /// An idle bound that no compute may have as its timeout.
    Idle(&'static str, IdleOutOfRange),
    /// The least is above the most.
    Crossed(&'static str, &'static str),
}

impl fmt::Display for BoundsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(m) => write!(f, "auto: {m}"),
            Self::Zero(field) => write!(f, "auto.{field} must be positive"),
            Self::Idle(field, e) => write!(f, "auto.{field}: {e}"),
            Self::Crossed(min, max) => write!(f, "auto.{min} is above auto.{max}"),
        }
    }
}

impl std::error::Error for BoundsError {}

impl Bounds {
    /// Reads and checks bounds that a person gives.
    ///
    /// # Errors
    /// [`BoundsError`].
    pub fn from_json(value: &Value, range: IdleRange) -> Result<Self, BoundsError> {
        // serde reads a struct from a sequence too.
        if !value.is_object() {
            return Err(BoundsError::Malformed("expected an object".to_owned()));
        }
        let bounds = Self::deserialize(value).map_err(|e| BoundsError::Malformed(e.to_string()))?;
        for (field, set) in [
            ("idle_timeout_min_s", bounds.idle_timeout_min_s),
            ("idle_timeout_max_s", bounds.idle_timeout_max_s),
        ] {
            range.check(set).map_err(|e| BoundsError::Idle(field, e))?;
        }
        for (field, set) in [
            ("concurrency_min", bounds.concurrency_min),
            ("concurrency_max", bounds.concurrency_max),
        ] {
            if set == Some(0) {
                return Err(BoundsError::Zero(field));
            }
        }
        for (min, max, names) in [
            (
                bounds.idle_timeout_min_s,
                bounds.idle_timeout_max_s,
                ("idle_timeout_min_s", "idle_timeout_max_s"),
            ),
            (
                bounds.concurrency_min,
                bounds.concurrency_max,
                ("concurrency_min", "concurrency_max"),
            ),
        ] {
            if let (Some(min), Some(max)) = (min, max)
                && min > max
            {
                return Err(BoundsError::Crossed(names.0, names.1));
            }
        }
        Ok(bounds)
    }
}

/// `computes.auto_values`: what Auto chose, by field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Values {
    /// The idle timeout in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<u32>,
    /// Concurrent queries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<u32>,
}

/// The fields of [`Bounds`] this version reads.
pub(crate) const BOUNDS_FIELDS: &[&str] = &[
    "idle_timeout_min_s",
    "idle_timeout_max_s",
    "concurrency_min",
    "concurrency_max",
];

/// The fields of [`Values`] this version reads.
pub(crate) const VALUES_FIELDS: &[&str] = &["idle_timeout", "concurrency"];

/// A stored object with only the `fields` this version knows; `None` for anything that is not an object (serde would
/// read a struct from an array too), which the read refuses.
fn known_fields(stored: &Value, fields: &[&str]) -> Option<Value> {
    stored.as_object().map(|map| {
        Value::Object(
            map.iter()
                .filter(|(k, _)| fields.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    })
}

/// Why Auto changed a knob: the stored `reason` word of a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// `idle_timeout`: three unused stops, shorter.
    Unused,
    /// `idle_timeout`: a returned stop, longer.
    Returned,
    /// `idle_timeout`: Auto's value was above the install's lowered maximum.
    InstallMax,
    /// `concurrency`: queries waited for a slot while the slots were full, higher.
    QueueWait,
    /// `concurrency`: queries spilled in every slice, lower (or a raise held).
    Spill,
    /// `concurrency`: queries were aborted out of memory, lower (or a raise held).
    Oom,
}

impl Reason {
    /// The stored word.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unused => "idle_unused",
            Self::Returned => "idle_returned",
            Self::InstallMax => "install_max",
            Self::QueueWait => "queue_wait",
            Self::Spill => "spill",
            Self::Oom => "oom",
        }
    }
}

/// A compute's mode with all that Auto keeps on its row.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Auto {
    /// The mode.
    pub mode: Mode,
    /// What Auto's values stay within.
    pub bounds: Bounds,
    /// The fields that a person set: Auto does not move them.
    pub pinned: BTreeSet<Knob>,
    /// Auto's own values.
    pub values: Values,
    /// Words of the `pinned` column that this version does not know (a later release's knob), kept and written back:
    /// this version does not move those knobs anyway.
    pub unknown_pinned: Vec<String>,
}

impl Auto {
    /// From the four columns of `computes`. What this version does not know does not fail the read, so a rolling
    /// upgrade to a release with a new mode, knob or bound leaves the older process's list, Home and pass working
    /// (review of #43, P3 1): an unknown mode is `fixed` (nothing moves), an unknown pin is kept in
    /// [`Auto::unknown_pinned`], and unknown fields of the bounds and of Auto's values are left out.
    ///
    /// # Errors
    /// A known field of the bounds or values with a value of the wrong type, or a column that is not an object.
    pub fn from_columns(
        mode: &str,
        bounds: &Value,
        pinned: &[String],
        values: &Value,
    ) -> Result<Self, ParseError> {
        let mut known = BTreeSet::new();
        let mut unknown_pinned = Vec::new();
        for word in pinned {
            match Knob::parse(word) {
                Ok(knob) => {
                    known.insert(knob);
                }
                Err(_) => unknown_pinned.push(word.clone()),
            }
        }
        Ok(Self {
            mode: Mode::parse(mode).unwrap_or(Mode::Fixed),
            bounds: known_fields(bounds, BOUNDS_FIELDS)
                .and_then(|v| Bounds::deserialize(v).ok())
                .ok_or_else(|| ParseError::new("auto_bounds", &bounds.to_string()))?,
            pinned: known,
            values: known_fields(values, VALUES_FIELDS)
                .and_then(|v| Values::deserialize(v).ok())
                .ok_or_else(|| ParseError::new("auto_values", &values.to_string()))?,
            unknown_pinned,
        })
    }

    /// The words of the `pinned` column, with the ones this version does not know.
    #[must_use]
    pub fn pinned_words(&self) -> Vec<String> {
        self.pinned
            .iter()
            .map(|k| k.as_str().to_owned())
            .chain(self.unknown_pinned.iter().cloned())
            .collect()
    }

    /// Whether Auto may move `knob`.
    #[must_use]
    pub fn moves(&self, knob: Knob) -> bool {
        self.mode == Mode::Auto && !self.pinned.contains(&knob)
    }

    /// Changes the mode. `fixed` drops what Auto chose.
    pub fn set_mode(&mut self, mode: Mode) {
        self.mode = mode;
        if mode == Mode::Fixed {
            self.values = Values::default();
        }
    }

    /// A person set `knob`: their value stands, and Auto's is gone.
    pub fn pin(&mut self, knob: Knob) {
        self.pinned.insert(knob);
        self.forget(knob);
    }

    /// Drops Auto's value of `knob`.
    pub const fn forget(&mut self, knob: Knob) {
        match knob {
            Knob::IdleTimeout => self.values.idle_timeout = None,
            Knob::Concurrency => self.values.concurrency = None,
        }
    }

    /// The idle timeout in effect, from the compute's own one. `None` stays `None`: a compute that is always on, or
    /// that stops after its run, has no timeout to move.
    #[must_use]
    pub fn idle_timeout(&self, own: Option<u32>) -> Option<u32> {
        let own = own?;
        if !self.moves(Knob::IdleTimeout) {
            return Some(own);
        }
        let least = self.bounds.idle_timeout_min_s.unwrap_or(IDLE_MIN_SECONDS);
        let most = self.bounds.idle_timeout_max_s.unwrap_or(own).max(least);
        Some(self.values.idle_timeout.unwrap_or(own).clamp(least, most))
    }

    /// The limits in effect, from the compute's own ones. With no value for `concurrency` at all the bound is the
    /// limit, since no limit would be above it.
    #[must_use]
    pub fn limits(&self, own: Limits) -> Limits {
        if !self.moves(Knob::Concurrency) {
            return own;
        }
        let least = self.bounds.concurrency_min.unwrap_or(1);
        let most = self.bounds.concurrency_max.unwrap_or(u32::MAX);
        let chosen = self.values.concurrency.or(own.concurrency);
        Limits {
            concurrency: chosen
                .map(|c| c.clamp(least, most))
                .or(self.bounds.concurrency_max),
            ..own
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn auto() -> Auto {
        Auto {
            mode: Mode::Auto,
            ..Auto::default()
        }
    }

    fn concurrency(own: Option<u32>) -> Limits {
        Limits {
            concurrency: own,
            max_queued: Some(7),
            ..Limits::default()
        }
    }

    #[test]
    fn autos_value_is_clamped_to_the_bounds_of_now() {
        let mut a = auto();
        a.values.concurrency = Some(8);
        assert_eq!(a.limits(concurrency(Some(2))), concurrency(Some(8)));
        a.bounds.concurrency_max = Some(4);
        assert_eq!(a.limits(concurrency(Some(2))), concurrency(Some(4)));
        a.values.concurrency = Some(1);
        a.bounds.concurrency_min = Some(3);
        assert_eq!(a.limits(concurrency(Some(2))), concurrency(Some(3)));

        a.values.idle_timeout = Some(900);
        a.bounds.idle_timeout_max_s = Some(1200);
        assert_eq!(a.idle_timeout(Some(600)), Some(900));
        a.bounds.idle_timeout_max_s = Some(300);
        assert_eq!(a.idle_timeout(Some(600)), Some(300));
    }

    #[test]
    fn without_a_longest_timeout_auto_only_shortens() {
        let mut a = auto();
        assert_eq!(a.idle_timeout(Some(600)), Some(600));
        a.values.idle_timeout = Some(900);
        assert_eq!(a.idle_timeout(Some(600)), Some(600));
        a.values.idle_timeout = Some(120);
        assert_eq!(a.idle_timeout(Some(600)), Some(120));
        // A shortest one above the compute's own is what the person asked for.
        a.bounds.idle_timeout_min_s = Some(700);
        assert_eq!(a.idle_timeout(Some(600)), Some(700));
        assert_eq!(a.idle_timeout(None), None);
    }

    #[test]
    fn no_limit_is_above_a_concurrency_bound() {
        let mut a = auto();
        assert_eq!(a.limits(concurrency(None)), concurrency(None));
        a.bounds.concurrency_max = Some(4);
        assert_eq!(a.limits(concurrency(None)), concurrency(Some(4)));
    }

    #[test]
    fn a_pinned_field_and_a_fixed_compute_have_their_own_values() {
        let mut a = auto();
        a.values = Values {
            idle_timeout: Some(120),
            concurrency: Some(8),
        };
        a.bounds.concurrency_max = Some(1);
        a.pin(Knob::Concurrency);
        assert_eq!(a.values.concurrency, None);
        assert_eq!(a.limits(concurrency(Some(2))), concurrency(Some(2)));
        assert_eq!(a.idle_timeout(Some(600)), Some(120));

        a.pinned.clear();
        a.set_mode(Mode::Fixed);
        assert_eq!(a.values, Values::default());
        assert_eq!(a.limits(concurrency(Some(2))), concurrency(Some(2)));
        assert_eq!(a.idle_timeout(Some(600)), Some(600));
    }

    #[test]
    fn bounds_are_checked() -> Result<(), Box<dyn std::error::Error>> {
        let range = IdleRange::up_to(3600)?;
        let read = |v: Value| Bounds::from_json(&v, range).map_err(|e| e.to_string());
        let good = json!({ "idle_timeout_min_s": 60, "idle_timeout_max_s": 3600, "concurrency_min": 2,
                           "concurrency_max": 2 });
        assert_eq!(serde_json::to_value(read(good.clone())?)?, good);
        assert_eq!(read(json!({}))?, Bounds::default());
        for (bad, says) in [
            (json!([60]), "expected an object"),
            (json!({ "size_max": 3 }), "size_max"),
            (json!({ "concurrency_max": "3" }), "invalid type"),
            (
                json!({ "concurrency_min": 0 }),
                "concurrency_min must be positive",
            ),
            (
                json!({ "idle_timeout_min_s": 59 }),
                "idle_timeout_min_s: idle timeout 59 s",
            ),
            (
                json!({ "idle_timeout_max_s": 3601 }),
                "idle_timeout_max_s: idle timeout 3601 s",
            ),
            (
                json!({ "concurrency_min": 3, "concurrency_max": 2 }),
                "concurrency_min is above",
            ),
            (
                json!({ "idle_timeout_min_s": 70, "idle_timeout_max_s": 60 }),
                "idle_timeout_min_s is above",
            ),
        ] {
            let e = read(bad.clone()).err().unwrap_or_default();
            assert!(e.contains(says), "{bad}: {e}");
        }
        Ok(())
    }

    #[test]
    fn the_columns_read_back() -> Result<(), ParseError> {
        let pinned = vec!["concurrency".to_owned(), "idle_timeout".to_owned()];
        let a = Auto::from_columns(
            "auto",
            &json!({ "concurrency_max": 4 }),
            &pinned,
            &json!({ "idle_timeout": 120 }),
        )?;
        assert_eq!(a.bounds.concurrency_max, Some(4));
        assert_eq!(a.values.idle_timeout, Some(120));
        assert_eq!(a.pinned_words(), ["idle_timeout", "concurrency"]);
        let none = json!({});
        assert!(
            Auto::from_columns("auto", &json!({ "concurrency_max": "4" }), &[], &none).is_err()
        );
        assert!(Auto::from_columns("auto", &none, &[], &json!([1])).is_err());
        Ok(())
    }

    /// A later release's mode, knob or bound does not fail an older process's read (review of #43, P3 1).
    #[test]
    fn what_this_version_does_not_know_is_read_as_doing_nothing() -> Result<(), ParseError> {
        let none = json!({});
        let later = Auto::from_columns("cost", &none, &[], &json!({ "idle_timeout": 120 }))?;
        assert_eq!(later.mode, Mode::Fixed);
        assert!(!later.moves(Knob::IdleTimeout));
        assert_eq!(later.idle_timeout(Some(600)), Some(600));
        let pins = vec!["memory".to_owned(), "concurrency".to_owned()];
        let a = Auto::from_columns(
            "auto",
            &json!({ "concurrency_max": 4, "memory_max_bytes": 1 }),
            &pins,
            &json!({ "concurrency": 3, "memory": 1 }),
        )?;
        assert_eq!(a.bounds.concurrency_max, Some(4));
        assert_eq!(a.values.concurrency, Some(3));
        assert!(!a.moves(Knob::Concurrency));
        assert!(a.moves(Knob::IdleTimeout));
        assert_eq!(a.pinned_words(), ["concurrency", "memory"]);
        Ok(())
    }
}
