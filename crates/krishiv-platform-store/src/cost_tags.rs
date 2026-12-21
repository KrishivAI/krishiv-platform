// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Cost tags: the keys an organization declares, the rules for a tag's value, and which tags one query counts
//! under. The modules that keep tags on an object (computes, jobs), the split of usage (records) and the routes of
//! the declared keys (`krishiv-platform-cost`) all take the rules from here, so there is one copy.
//!
//! **Declared keys.** An organization declares at most [`MAX_KEYS`] keys. They are one document, the row
//! [`SETTING`] of `org_settings`, with one version: a change replaces the whole list ([`declare`]). The key
//! [`QUERY_TAG`] is always declared and is not one of them. [`SOURCE`] can never be declared: the platform writes
//! it.
//!
//! **Values** are 1 to [`MAX_VALUE_CHARS`] characters (Unicode scalar values) without control characters, compared
//! exactly: `Apollo` and `apollo` are two values. A value is never cut short, since two cut values could become one.
//!
//! **On an object** a change is merged by key ([`merge`]); a key that is not declared, or a value that breaks the
//! rule, is the caller's mistake and is refused by name. A key that was declared once and is not any more stays on
//! the object, can be removed but not set, and counts for nothing.
//!
//! **From a client** nothing is refused ([`client_tags`]): what is not a cost tag is left out and the query runs. A
//! client's tag is a claim, not a fact.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::{StoreError, TenantTx};

/// The most keys an organization declares, [`QUERY_TAG`] not counted.
pub const MAX_KEYS: usize = 10;
/// The longest key, in characters (all of them ASCII).
pub const MAX_KEY_CHARS: usize = 32;
/// The longest value, in characters.
pub const MAX_VALUE_CHARS: usize = 128;
/// The longest description of a declared key, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 200;
/// The key that is always declared: one free string, for a client that knows no other key.
pub const QUERY_TAG: &str = "query_tag";
/// The key only the platform writes.
pub const SOURCE: &str = "source";
/// The `org_settings` key of the declared list.
pub const SETTING: &str = "cost_tags";

/// The tags of one object, session or query: value by key.
pub type Tags = BTreeMap<String, String>;

/// A change of an object's tags: a value to set, or `None` to remove the key.
pub type TagChanges = BTreeMap<String, Option<String>>;

/// One declared key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredKey {
    /// The key: a lower case letter, then lower case letters, digits and `_`.
    pub key: String,
    /// What it is for, in the admin's words; may be empty.
    pub description: String,
}

/// An organization's declared keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declared {
    /// The keys in the admin's order, without [`QUERY_TAG`].
    pub keys: Vec<DeclaredKey>,
    /// Raised by every change; `0` while nothing was ever declared.
    pub version: i64,
}

impl Declared {
    /// Whether a tag of `key` counts: a declared key, or [`QUERY_TAG`].
    #[must_use]
    pub fn counts(&self, key: &str) -> bool {
        key == QUERY_TAG || self.keys.iter().any(|k| k.key == key)
    }
}

/// What is wrong with a declared list or with a change of an object's tags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// More than [`MAX_KEYS`] keys.
    TooManyKeys,
    /// The text of the key at this place of the list is not a key.
    KeyForm(usize),
    /// The key at this place of the list is [`QUERY_TAG`] or [`SOURCE`].
    KeyReserved(usize),
    /// The key at this place of the list is there already.
    KeyTwice(usize),
    /// The description at this place of the list is too long or has a character that is not allowed.
    Description(usize),
    /// A tag is set whose key is not declared.
    NotDeclared(String),
    /// The value set for this key breaks the rule.
    Value(String),
}

/// Whether `key` has a key's form.
#[must_use]
pub fn is_key(key: &str) -> bool {
    key.len() <= MAX_KEY_CHARS
        && key.starts_with(|c: char| c.is_ascii_lowercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Whether `value` is a tag's value.
#[must_use]
pub fn is_value(value: &str) -> bool {
    !value.is_empty() && is_text(value, MAX_VALUE_CHARS)
}

/// At most `max` characters, none of them a control character or one that turns the direction of the text around it.
fn is_text(text: &str, max: usize) -> bool {
    text.chars().take(max + 1).count() <= max
        && !text.chars().any(|c| c.is_control() || turns_direction(c))
}

/// Whether `c` is a bidirectional embedding, override or isolate: text with one can be shown in another order than it
/// is stored in.
fn turns_direction(c: char) -> bool {
    matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Checks a list of keys to declare.
///
/// # Errors
/// Every [`Problem`] of the list, in its order.
pub fn check_keys(keys: &[DeclaredKey]) -> Result<(), Vec<Problem>> {
    let mut problems = Vec::new();
    if keys.len() > MAX_KEYS {
        problems.push(Problem::TooManyKeys);
    }
    for (at, declared) in keys.iter().enumerate() {
        if !is_key(&declared.key) {
            problems.push(Problem::KeyForm(at));
        } else if [QUERY_TAG, SOURCE].contains(&declared.key.as_str()) {
            problems.push(Problem::KeyReserved(at));
        } else if keys.iter().take(at).any(|k| k.key == declared.key) {
            problems.push(Problem::KeyTwice(at));
        }
        if !is_text(&declared.description, MAX_DESCRIPTION_CHARS) {
            problems.push(Problem::Description(at));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems)
    }
}

/// The tags of an object after `changes`: a value sets its key, `None` removes it, every other key stays. For a
/// new object `current` is empty.
///
/// # Errors
/// Every [`Problem`] of the changes, in key order; nothing is merged then.
pub fn merge(
    current: &Tags,
    changes: &TagChanges,
    declared: &Declared,
) -> Result<Tags, Vec<Problem>> {
    let mut merged = current.clone();
    let mut problems = Vec::new();
    for (key, value) in changes {
        match value {
            None => {
                merged.remove(key);
            }
            Some(_) if !declared.counts(key) => problems.push(Problem::NotDeclared(key.clone())),
            Some(value) if !is_value(value) => problems.push(Problem::Value(key.clone())),
            Some(value) => {
                merged.insert(key.clone(), value.clone());
            }
        }
    }
    if problems.is_empty() {
        Ok(merged)
    } else {
        Err(problems)
    }
}

/// What a client's tags come to ([`client_tags`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientTags {
    /// The cost tags among them.
    pub tags: Tags,
    /// How many had a key that counts and a value that breaks the rule; for a metric.
    pub bad_values: usize,
}

/// The cost tags among the tags a client set on its session, as the engine recorded them.
///
/// Spark Connect's tags are plain strings: the engine records `addTag("project=apollo")` as the key
/// `project=apollo` with an empty value. So a tag with an empty value is read as `key=value`, cut at the first `=`.
/// Of several values of one key the first in byte order counts, and a value the engine recorded under its own key
/// comes before any that was read out of a string.
#[must_use]
pub fn client_tags<'a>(
    recorded: impl IntoIterator<Item = (&'a str, &'a str)>,
    declared: &Declared,
) -> ClientTags {
    // `false` sorts first: a value under its own key, then those read out of a string, each in byte order.
    let mut best: BTreeMap<&str, (bool, &str)> = BTreeMap::new();
    let mut bad_values = 0;
    for (key, value) in recorded {
        let (key, value, read_out) = match key.split_once('=') {
            Some((key, rest)) if value.is_empty() => (key, rest, true),
            _ => (key, value, false),
        };
        // A tag of the key alone (`addTag("project")`) is a plain tag, not a cost tag with a bad value.
        if !declared.counts(key) || (value.is_empty() && !read_out) {
            continue;
        }
        if !is_value(value) {
            bad_values += 1;
            continue;
        }
        let found = (read_out, value);
        best.entry(key)
            .and_modify(|b| *b = (*b).min(found))
            .or_insert(found);
    }
    ClientTags {
        tags: best
            .into_iter()
            .map(|(key, (_, value))| (key.to_owned(), value.to_owned()))
            .collect(),
        bad_values,
    }
}

/// The cost tags of one query: its job run's, then its session's, then its compute's, the first that has a key
/// deciding it. Only keys that count are in the answer.
#[must_use]
pub fn effective(job: &Tags, session: &Tags, compute: &Tags, declared: &Declared) -> Tags {
    let mut tags = Tags::new();
    for (key, value) in job.iter().chain(session).chain(compute) {
        if declared.counts(key) && !tags.contains_key(key) {
            tags.insert(key.clone(), value.clone());
        }
    }
    tags
}

/// The declared keys of the organization `org`, whose transaction `tx` is, or that of one of its workspaces; empty
/// with version `0` when nothing was ever declared.
///
/// # Errors
/// The database's, and a stored list that is not one.
pub async fn declared(tx: &mut TenantTx, org: Uuid) -> Result<Declared, StoreError> {
    read(tx, READ, org).await
}

const READ: &str = "SELECT value, version FROM org_settings WHERE org_id = $1 AND key = $2";
const READ_LOCKED: &str =
    "SELECT value, version FROM org_settings WHERE org_id = $1 AND key = $2 FOR UPDATE";

async fn read(
    conn: &mut PgConnection,
    sql: &'static str,
    org: Uuid,
) -> Result<Declared, StoreError> {
    let row: Option<(String, i64)> = sqlx::query_as(sql)
        .bind(org)
        .bind(SETTING)
        .fetch_optional(conn)
        .await?;
    let Some((value, version)) = row else {
        return Ok(Declared::default());
    };
    let keys = serde_json::from_str(&value)
        .map_err(|e| StoreError::Database(sqlx::Error::Decode(Box::new(e))))?;
    Ok(Declared { keys, version })
}

/// The declared keys of the organization `org`, whose transaction `tx` is, held against every other change until it
/// ends. The row is made when there is none, at version `0`, so that two first changes wait for each other too.
///
/// # Errors
/// As [`declared`].
pub async fn declared_for_change(tx: &mut TenantTx, org: Uuid) -> Result<Declared, StoreError> {
    sqlx::query(
        "INSERT INTO org_settings (org_id, key, value, version) VALUES ($1, $2, '[]', 0) \
         ON CONFLICT (org_id, key) DO NOTHING",
    )
    .bind(org)
    .bind(SETTING)
    .execute(&mut **tx)
    .await?;
    read(tx, READ_LOCKED, org).await
}

/// Replaces the declared keys of the organization `org` with `keys`, set by the principal `by`, and answers the new version. The caller has
/// checked its right and the list ([`check_keys`]), and holds the row ([`declared_for_change`]).
///
/// # Errors
/// The database's; a row that is not there is one.
pub async fn declare(
    tx: &mut TenantTx,
    org: Uuid,
    keys: &[DeclaredKey],
    by: Uuid,
) -> Result<i64, StoreError> {
    let value = serde_json::to_string(keys)
        .map_err(|e| StoreError::Database(sqlx::Error::Encode(Box::new(e))))?;
    let version = sqlx::query_scalar(
        "UPDATE org_settings SET value = $3, version = version + 1, set_by = $4, set_at = now() \
         WHERE org_id = $1 AND key = $2 RETURNING version",
    )
    .bind(org)
    .bind(SETTING)
    .bind(value)
    .bind(by)
    .fetch_one(&mut **tx)
    .await?;
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared_keys(keys: &[&str]) -> Declared {
        Declared {
            keys: keys.iter().map(|k| key(k)).collect(),
            version: 1,
        }
    }

    fn key(key: &str) -> DeclaredKey {
        DeclaredKey {
            key: key.to_owned(),
            description: String::new(),
        }
    }

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    fn changes(pairs: &[(&str, Option<&str>)]) -> TagChanges {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn a_key_is_lower_case_ascii_and_at_most_32_long() {
        for good in ["a", "project", "cost_center_2", &"a".repeat(32)] {
            assert!(is_key(good), "{good}");
        }
        for bad in [
            "",
            "2a",
            "_a",
            "Project",
            "a-b",
            "a b",
            "é",
            &"a".repeat(33),
        ] {
            assert!(!is_key(bad), "{bad}");
        }
    }

    #[test]
    fn a_value_is_counted_in_characters_and_has_no_control_character() {
        assert!(is_value("Apollo 11, phase = 2"));
        assert!(is_value(&"é".repeat(128)));
        assert!(!is_value(&"é".repeat(129)));
        assert!(!is_value(""));
        assert!(!is_value("a\nb"));
        assert!(!is_value("a\u{85}b"));
        for turning in ['\u{202A}', '\u{202E}', '\u{2066}', '\u{2069}'] {
            assert!(!is_value(&format!("a{turning}b")), "{turning:?}");
        }
        for beside in ['\u{2029}', '\u{202F}', '\u{2065}', '\u{206A}'] {
            assert!(is_value(&format!("a{beside}b")), "{beside:?}");
        }
    }

    #[test]
    fn a_list_names_every_problem_by_its_place() {
        assert_eq!(check_keys(&[key("project"), key("team")]), Ok(()));
        let mut long = key("ok");
        long.description = "x".repeat(MAX_DESCRIPTION_CHARS + 1);
        assert_eq!(
            check_keys(&[
                key("a"),
                key("A"),
                key("a"),
                key("source"),
                key("query_tag"),
                long
            ]),
            Err(vec![
                Problem::KeyForm(1),
                Problem::KeyTwice(2),
                Problem::KeyReserved(3),
                Problem::KeyReserved(4),
                Problem::Description(5),
            ])
        );
    }

    #[test]
    fn ten_keys_are_declared_and_not_eleven() {
        let keys: Vec<DeclaredKey> = (0..11).map(|n| key(&format!("k{n}"))).collect();
        assert_eq!(check_keys(&keys[..10]), Ok(()));
        assert_eq!(check_keys(&keys), Err(vec![Problem::TooManyKeys]));
    }

    #[test]
    fn a_change_of_an_object_sets_removes_and_keeps() {
        let declared = declared_keys(&["project", "env"]);
        let current = tags(&[("project", "apollo"), ("env", "prod"), ("old", "x")]);
        let merged = merge(
            &current,
            &changes(&[
                ("project", Some("gemini")),
                ("env", None),
                ("absent", None),
                ("query_tag", Some("nightly")),
            ]),
            &declared,
        );
        // `old` is not declared any more: it stays until it is removed.
        assert_eq!(
            merged,
            Ok(tags(&[
                ("old", "x"),
                ("project", "gemini"),
                ("query_tag", "nightly")
            ]))
        );
        assert_eq!(
            merge(&current, &changes(&[("old", None)]), &declared),
            Ok(tags(&[("project", "apollo"), ("env", "prod")]))
        );
    }

    #[test]
    fn an_object_takes_no_undeclared_key_and_no_bad_value() {
        let declared = declared_keys(&["project"]);
        let current = tags(&[("old", "x")]);
        assert_eq!(
            merge(
                &current,
                &changes(&[
                    ("old", Some("x")),
                    ("project", Some("")),
                    ("source", Some("jobs"))
                ]),
                &declared
            ),
            Err(vec![
                Problem::NotDeclared("old".to_owned()),
                Problem::Value("project".to_owned()),
                Problem::NotDeclared("source".to_owned()),
            ])
        );
    }

    #[test]
    fn a_client_string_is_cut_at_the_first_equals_sign() {
        let declared = declared_keys(&["project"]);
        let found = client_tags(
            [
                ("project=a=b", ""),
                ("query_tag=nightly", ""),
                ("other=x", ""),
                ("plain", ""),
            ],
            &declared,
        );
        assert_eq!(
            found.tags,
            tags(&[("project", "a=b"), ("query_tag", "nightly")])
        );
        assert_eq!(found.bad_values, 0);
    }

    #[test]
    fn of_two_client_values_the_first_in_byte_order_counts_and_a_native_one_wins() {
        let declared = declared_keys(&["project"]);
        for recorded in [
            [("project=b", ""), ("project=a", "")],
            [("project=a", ""), ("project=b", "")],
        ] {
            assert_eq!(
                client_tags(recorded, &declared).tags,
                tags(&[("project", "a")])
            );
        }
        assert_eq!(
            client_tags([("project=a", ""), ("project", "z")], &declared).tags,
            tags(&[("project", "z")])
        );
        // A key with `=` in it and a value of its own is no string to cut, and no declared key.
        assert_eq!(
            client_tags([("project=a", "v")], &declared),
            ClientTags::default()
        );
    }

    #[test]
    fn a_bad_client_value_is_counted_and_never_cut_short() {
        let declared = declared_keys(&["project"]);
        let long = format!("project={}", "x".repeat(129));
        let found = client_tags(
            [
                (long.as_str(), ""),
                ("project=", ""),
                ("project", ""),
                ("project=ok", ""),
                ("undeclared=", ""),
            ],
            &declared,
        );
        assert_eq!(found.tags, tags(&[("project", "ok")]));
        // The key alone is a plain tag and not counted.
        assert_eq!(found.bad_values, 2);
    }

    #[test]
    fn the_job_decides_before_the_session_and_the_session_before_the_compute() {
        let declared = declared_keys(&["a", "b", "c"]);
        let found = effective(
            &tags(&[("a", "job")]),
            &tags(&[("a", "session"), ("b", "session")]),
            &tags(&[
                ("a", "compute"),
                ("b", "compute"),
                ("c", "compute"),
                ("old", "x"),
            ]),
            &declared,
        );
        assert_eq!(
            found,
            tags(&[("a", "job"), ("b", "session"), ("c", "compute")])
        );
    }
}
