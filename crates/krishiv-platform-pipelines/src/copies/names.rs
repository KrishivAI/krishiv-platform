// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The names of a copy: its pipeline and its schemas.
//!
//! A person must be able to tell whose copy a schema is, and two copies must never share one. So each name keeps a
//! readable part and ends in a few hex digits of an id: a principal's name can change or repeat, its id cannot.
//! A name never decides whether a schema belongs to a copy: only the schema's `copy_of` does.

use std::fmt::Write as _;

use sha2::{Digest as _, Sha256};
use uuid::Uuid;

/// The most characters of a schema's name, as the catalog has it.
const MAX_SCHEMA_CHARS: usize = 255;
/// The most characters of a pipeline's name.
const MAX_PIPELINE_CHARS: usize = crate::checks::MAX_NAME_CHARS;
/// The most characters that a principal's name gives to the names of a copy.
const MAX_USER_CHARS: usize = 25;

/// What tells the copies of one pipeline apart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Whose {
    /// A person's own copy, with the part [`user_part`] gives.
    User(String),
    /// The copy of a pull request.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "a deploy from a pull request will make these")
    )]
    Pr(u32),
}

impl Whose {
    /// The part of the copy's names that tells it apart.
    pub(crate) fn label(&self) -> String {
        match self {
            Self::User(user) => user.clone(),
            Self::Pr(number) => format!("pr{number}"),
        }
    }
}

/// The part of a copy's names that stands for its owner: at most 32 characters of `[a-z0-9_]`.
pub(crate) fn user_part(name: &str, id: Uuid) -> String {
    let readable: String = name
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' | '_' => c,
            _ => '_',
        })
        .take(MAX_USER_CHARS)
        .collect();
    format!("{readable}_{}", short_hash(id.as_bytes()))
}

/// The name of a copy of the pipeline `source`, whose own name is cut where both parts do not fit.
pub(crate) fn pipeline_name(source: &str, whose: &Whose) -> String {
    let end = format!("_{}", whose.label());
    let room = MAX_PIPELINE_CHARS.saturating_sub(end.chars().count());
    let mut name: String = source.chars().take(room).collect();
    name.push_str(&end);
    name
}

/// The name of the schema where a copy of the pipeline `pipeline` keeps what the pipeline has in `schema`.
///
/// The end is never cut. A schema's name that is cut gets a hash of the whole name, so that two long names with the
/// same start stay two schemas.
///
/// `label` is that of the copy's row, as [`Whose::label`] gave it when the copy was made.
pub(crate) fn schema_name(schema: &str, label: &str, pipeline: Uuid) -> String {
    let end = format!("_{label}_{}", short_hash(pipeline.as_bytes()));
    let room = MAX_SCHEMA_CHARS.saturating_sub(end.chars().count());
    if schema.chars().count() <= room {
        return format!("{schema}{end}");
    }
    let hash = short_hash(schema.as_bytes());
    let kept: String = schema
        .chars()
        .take(room.saturating_sub(hash.len() + 1))
        .collect();
    format!("{kept}_{hash}{end}")
}

/// The first 6 hex digits of the SHA-256 of `bytes`.
fn short_hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .take(3)
        .fold(String::with_capacity(6), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIPELINE: Uuid = Uuid::from_u128(7);
    const OTHER: Uuid = Uuid::from_u128(8);

    fn asha() -> Whose {
        Whose::User(user_part("Asha Rao", Uuid::from_u128(1)))
    }

    #[test]
    fn a_principals_part_is_readable_and_its_own() {
        let one = user_part("Asha.Rao@x", Uuid::from_u128(1));
        assert!(one.starts_with("asha_rao_x_"), "{one}");
        assert_eq!(one.len(), "asha_rao_x_".len() + 6);
        assert_ne!(one, user_part("Asha.Rao@x", Uuid::from_u128(2)));
        // Two names that read the same after the change of characters are still two people.
        assert_ne!(one, user_part("asha rao x", Uuid::from_u128(2)));
    }

    #[test]
    fn a_principals_part_has_a_limit_and_only_plain_characters() {
        for name in ["Å".repeat(200), "名前".to_owned(), String::new()] {
            let part = user_part(&name, PIPELINE);
            assert!(part.chars().count() <= 32, "{part}");
            assert!(
                part.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            );
        }
    }

    #[test]
    fn a_pipelines_name_cuts_only_the_source() {
        assert!(pipeline_name("orders", &asha()).starts_with("orders_asha_rao_"));
        assert_eq!(pipeline_name("orders", &Whose::Pr(12)), "orders_pr12");
        let long = pipeline_name(&"é".repeat(128), &asha());
        assert_eq!(long.chars().count(), 128);
        let Whose::User(user) = asha() else {
            unreachable!()
        };
        assert!(long.ends_with(&user));
    }

    #[test]
    fn a_schemas_name_says_whose_and_of_which_pipeline() {
        let name = schema_name("sales", &asha().label(), PIPELINE);
        assert!(name.starts_with("sales_asha_rao_"), "{name}");
        assert_ne!(name, schema_name("sales", &asha().label(), OTHER));
        assert!(schema_name("sales", &Whose::Pr(12).label(), PIPELINE).starts_with("sales_pr12_"));
    }

    #[test]
    fn long_schemas_with_the_same_start_stay_apart() {
        let (a, b) = (
            format!("{}a", "s".repeat(254)),
            format!("{}b", "s".repeat(254)),
        );
        let (one, two) = (
            schema_name(&a, &asha().label(), PIPELINE),
            schema_name(&b, &asha().label(), PIPELINE),
        );
        assert_ne!(one, two);
        for name in [&one, &two] {
            assert_eq!(name.chars().count(), 255);
            assert!(name.ends_with(&short_hash(PIPELINE.as_bytes())));
        }
        // A name that just fits is not cut.
        let end = schema_name("", &asha().label(), PIPELINE).chars().count();
        let fits = "s".repeat(255 - end);
        assert!(schema_name(&fits, &asha().label(), PIPELINE).starts_with(&format!("{fits}_asha")));
    }
}
