// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The condition every write of a stored output carries.

/// What must be true of the object for a write to happen.
///
/// A write without a condition could undo another tab's newer result, so the relay refuses it instead of letting the
/// last write win.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteCondition {
    /// `If-None-Match: *`: there is no object yet.
    Absent,
    /// `If-Match: "<version>"`: the object still has this version.
    Version(String),
}

/// The request's condition headers are not exactly one that the relay takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "a write of an output takes exactly one of `If-Match` with the version of a read and `If-None-Match: *`"
)]
pub struct ConditionError;

impl WriteCondition {
    /// The condition of a request, from its `If-Match` and `If-None-Match` values.
    ///
    /// # Errors
    /// [`ConditionError`] for neither or both, for `If-Match: *`, a weak tag or a list, and for an `If-None-Match` other
    /// than `*`.
    pub fn parse(
        if_match: Option<&str>,
        if_none_match: Option<&str>,
    ) -> Result<Self, ConditionError> {
        match (if_match, if_none_match) {
            (Some(tag), None) => version(tag).map(Self::Version),
            (None, Some(any)) if any.trim() == "*" => Ok(Self::Absent),
            _ => Err(ConditionError),
        }
    }

    /// Whether an object's version, `None` for no object, meets the condition. The storage decides for a real write;
    /// this is the same rule for a store without conditional writes.
    #[must_use]
    pub fn holds(&self, current: Option<&str>) -> bool {
        match self {
            Self::Absent => current.is_none(),
            Self::Version(version) => current == Some(version),
        }
    }
}

/// The version in one strong tag.
pub(crate) fn version(tag: &str) -> Result<String, ConditionError> {
    tag.trim()
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic() && b != b'"'))
        .map(str::to_owned)
        .ok_or(ConditionError)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exactly_one_condition_is_taken() {
        let seven = WriteCondition::Version("a-7".into());
        assert_eq!(
            WriteCondition::parse(Some("\"a-7\""), None),
            Ok(seven.clone())
        );
        assert_eq!(
            WriteCondition::parse(None, Some("*")),
            Ok(WriteCondition::Absent)
        );
        for (if_match, if_none_match) in [
            (None, None),
            (Some("\"7\""), Some("*")),
            (Some("*"), None),
            (Some("W/\"7\""), None),
            (Some("\"7\", \"8\""), None),
            (Some("\"\""), None),
            (Some("\""), None),
            (Some("7"), None),
            (None, Some("\"7\"")),
        ] {
            assert_eq!(
                WriteCondition::parse(if_match, if_none_match),
                Err(ConditionError),
                "{if_match:?} {if_none_match:?}"
            );
        }
        assert!(seven.holds(Some("a-7")) && !seven.holds(Some("a-8")) && !seven.holds(None));
        assert!(WriteCondition::Absent.holds(None) && !WriteCondition::Absent.holds(Some("a-7")));
    }
}
