// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the platform derives from a filed proposal before it stores it: the target, the object and the verb an approver
//! must hold, where the payload is held, its hash and the key that says two proposals are the same.
//!
//! Nothing here comes from the caller but the summary and the payload. The principal is the token's; the object is
//! read from the operation's own path parameter, through a rule the platform holds for each operation that takes
//! proposals.

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::api::FileProposal;
use crate::proposal::{PAYLOAD_MAX_BYTES, ProposalKind, RepeatKey};

/// The longest summary, in characters.
pub const SUMMARY_MAX_CHARS: usize = 500;

/// What the platform knows of one API operation that takes proposals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationRule {
    /// The type of the object the operation changes.
    pub object_type: &'static str,
    /// The verb an approver must hold on it.
    pub verb: &'static str,
    /// The path parameter that names the object.
    pub id_param: &'static str,
}

/// The operations that take proposals.
pub trait Operations {
    /// The rule of `operation`, if it takes proposals.
    fn rule(&self, operation: &str) -> Option<OperationRule>;
}

/// The object type and verb of a `diff`: a person who may write the file.
pub const DIFF_OBJECT_TYPE: &str = "file";
/// The verb of a `diff`.
pub const DIFF_VERB: &str = "write";

/// Where a payload is held. It is in exactly one place.
#[derive(Debug, Clone, PartialEq)]
pub enum PreparedPayload {
    /// In the row: the arguments of an `api` proposal.
    Here(Value),
    /// In the organization's storage: the free text of a `diff`.
    Storage(String),
}

/// A proposal as it is stored.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    /// What it changes.
    pub kind: ProposalKind,
    /// The operation's id or the file's.
    pub target: String,
    /// The proposer's one line.
    pub summary: String,
    /// Of a diff, the version read.
    pub base_version: Option<String>,
    /// The object it changes.
    pub object_type: String,
    /// That object's id.
    pub object_id: String,
    /// The verb the approver must hold.
    pub verb: String,
    /// What it would do.
    pub payload: PreparedPayload,
    /// The SHA-256 of the payload's bytes as filed. It only finds repeats of a filing: the stored `jsonb` does not
    /// keep those bytes, so it cannot be used to check what is applied.
    pub payload_sha256: [u8; 32],
    /// Its size in bytes.
    pub payload_bytes: u64,
}

impl Prepared {
    /// What makes another filing the same proposal.
    #[must_use]
    pub fn repeat_key(&self) -> RepeatKey {
        RepeatKey {
            kind: self.kind,
            target: self.target.clone(),
            base_version: self.base_version.clone(),
            payload_sha256: self.payload_sha256,
        }
    }
}

/// Why a filing is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The summary is empty, is too long, or has a line break, a control or a bidirectional control character.
    #[error("the summary must be one line of 1 to {SUMMARY_MAX_CHARS} characters")]
    Summary,
    /// The operation does not take proposals.
    #[error("the operation '{0}' takes no proposals")]
    UnknownOperation(String),
    /// The arguments are not an object, or do not name the object by the operation's path parameter.
    #[error("the arguments must name the object in `path.{0}`")]
    Object(&'static str),
    /// The arguments name another workspace than the token's.
    #[error("`path.ws` must be the workspace of the token")]
    OtherWorkspace,
    /// The diff is empty or the file or version is not named.
    #[error("a diff needs a file, the version read and a non-empty diff")]
    Diff,
    /// The payload is over the limit.
    #[error("the payload is {0} bytes; the most is {PAYLOAD_MAX_BYTES}")]
    TooLarge(u64),
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn summary(text: &str) -> Result<String, Refused> {
    let text = text.trim();
    if text.is_empty() || text.chars().count() > SUMMARY_MAX_CHARS || text.chars().any(hides) {
        return Err(Refused::Summary);
    }
    Ok(text.to_owned())
}

/// Whether `c` can make a line read as something else: a control character, a line or paragraph separator, or a
/// bidirectional control.
fn hides(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
        )
}

fn sized(bytes: usize) -> Result<u64, Refused> {
    let bytes = u64::try_from(bytes).unwrap_or(u64::MAX);
    if bytes > PAYLOAD_MAX_BYTES {
        return Err(Refused::TooLarge(bytes));
    }
    Ok(bytes)
}

/// Derives what is stored from what was filed.
///
/// # Errors
/// [`Refused`] says which rule the filing broke.
pub fn prepare(filed: FileProposal, operations: &dyn Operations) -> Result<Prepared, Refused> {
    match filed {
        FileProposal::Api {
            summary: line,
            operation,
            arguments,
        } => {
            let summary = summary(&line)?;
            let rule = operations
                .rule(&operation)
                .ok_or_else(|| Refused::UnknownOperation(operation.clone()))?;
            // No arguments is `{}`, in one place.
            let arguments = if arguments.is_null() {
                Value::Object(serde_json::Map::new())
            } else {
                arguments
            };
            let object_id = arguments
                .get("path")
                .and_then(|p| p.get(rule.id_param))
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or(Refused::Object(rule.id_param))?
                .to_owned();
            let bytes =
                serde_json::to_vec(&arguments).map_err(|_| Refused::Object(rule.id_param))?;
            Ok(Prepared {
                kind: ProposalKind::Api,
                target: operation,
                summary,
                base_version: None,
                object_type: rule.object_type.to_owned(),
                object_id,
                verb: rule.verb.to_owned(),
                payload_bytes: sized(bytes.len())?,
                payload_sha256: digest(&bytes),
                payload: PreparedPayload::Here(arguments),
            })
        }
        FileProposal::Diff {
            summary: line,
            file,
            base_version,
            diff,
        } => {
            let summary = summary(&line)?;
            if file.is_empty() || base_version.is_empty() || diff.trim().is_empty() {
                return Err(Refused::Diff);
            }
            Ok(Prepared {
                kind: ProposalKind::Diff,
                target: file.clone(),
                summary,
                base_version: Some(base_version),
                object_type: DIFF_OBJECT_TYPE.to_owned(),
                object_id: file,
                verb: DIFF_VERB.to_owned(),
                payload_bytes: sized(diff.len())?,
                payload_sha256: digest(diff.as_bytes()),
                payload: PreparedPayload::Storage(diff),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::unwrap_used, reason = "tests")]
    use super::*;
    use serde_json::json;

    struct One;
    impl Operations for One {
        fn rule(&self, operation: &str) -> Option<OperationRule> {
            (operation == "job.pause").then_some(OperationRule {
                object_type: "job",
                verb: "run",
                id_param: "job",
            })
        }
    }

    fn api(arguments: Value) -> FileProposal {
        FileProposal::Api {
            summary: "pause the nightly job".into(),
            operation: "job.pause".into(),
            arguments,
        }
    }

    #[test]
    fn the_object_comes_from_the_operations_own_parameter() {
        let p = prepare(api(json!({"path": {"job": "job_1"}})), &One).unwrap();
        assert_eq!(
            (
                p.object_type.as_str(),
                p.object_id.as_str(),
                p.verb.as_str()
            ),
            ("job", "job_1", "run")
        );
        assert_eq!(p.target, "job.pause");
        assert!(matches!(p.payload, PreparedPayload::Here(_)));
    }

    #[test]
    fn an_operation_that_takes_no_proposals_is_refused() {
        let filed = FileProposal::Api {
            summary: "x".into(),
            operation: "job.delete".into(),
            arguments: json!({}),
        };
        assert_eq!(
            prepare(filed, &One),
            Err(Refused::UnknownOperation("job.delete".into()))
        );
    }

    #[test]
    fn arguments_that_name_no_object_are_refused() {
        for arguments in [
            json!({}),
            json!(null),
            json!({"path": {"job": ""}}),
            json!({"path": {"job": 3}}),
        ] {
            assert_eq!(prepare(api(arguments), &One), Err(Refused::Object("job")));
        }
    }

    #[test]
    fn a_summary_is_one_line() {
        for bad in [
            "",
            "  ",
            "a\nb",
            "a\tb",
            "a\u{1b}[2Kb",
            "a\u{2028}b",
            "a\u{202e}b",
            "a\u{2066}b",
            &"x".repeat(SUMMARY_MAX_CHARS + 1),
        ] {
            let filed = FileProposal::Api {
                summary: bad.into(),
                operation: "job.pause".into(),
                arguments: json!({"path": {"job": "j"}}),
            };
            assert_eq!(prepare(filed, &One), Err(Refused::Summary));
        }
    }

    #[test]
    fn a_diff_is_held_in_storage_and_hashed_as_written() {
        let filed = FileProposal::Diff {
            summary: "fix the typo".into(),
            file: "fil_1".into(),
            base_version: "7".into(),
            diff: "-a\n+b\n".into(),
        };
        let p = prepare(filed, &One).unwrap();
        assert_eq!(p.payload_sha256, digest(b"-a\n+b\n"));
        assert_eq!(p.payload_bytes, 6);
        assert_eq!((p.object_type.as_str(), p.verb.as_str()), ("file", "write"));
        assert_eq!(p.repeat_key().base_version.as_deref(), Some("7"));
    }

    #[test]
    fn a_payload_over_the_limit_is_refused() {
        let filed = FileProposal::Diff {
            summary: "big".into(),
            file: "fil_1".into(),
            base_version: "1".into(),
            diff: "x".repeat(usize::try_from(PAYLOAD_MAX_BYTES).unwrap() + 1),
        };
        assert!(matches!(prepare(filed, &One), Err(Refused::TooLarge(_))));
    }

    #[test]
    fn the_same_filing_twice_has_one_key_and_another_version_has_another() {
        let a = prepare(api(json!({"path": {"job": "j"}})), &One).unwrap();
        let b = prepare(api(json!({"path": {"job": "j"}})), &One).unwrap();
        let c = prepare(api(json!({"path": {"job": "k"}})), &One).unwrap();
        assert_eq!(a.repeat_key(), b.repeat_key());
        assert_ne!(a.repeat_key(), c.repeat_key());
    }
}
