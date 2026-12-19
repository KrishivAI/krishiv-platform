// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Feature flags as the code declares them, and how one is evaluated: the workspace's rule, else the
//! organization's, else the organization's default, else the declared one. No percentage rollout and no
//! per-person targeting.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// A flag's value: on or off, or one of its variants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(untagged)]
pub enum FlagValue {
    /// A `bool` flag's value.
    Bool(bool),
    /// A `variant` flag's value.
    Variant(String),
}

/// What a flag may hold, with the value it has when nothing was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlagKind {
    /// On or off.
    Bool {
        /// The declared default.
        default: bool,
    },
    /// One of a closed list.
    Variant {
        /// The values it may hold.
        variants: &'static [&'static str],
        /// The declared default, one of `variants`.
        default: &'static str,
    },
}

/// A flag the code declares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Flag {
    /// Its key: 3 to 64 of `a-z 0-9 _ .`.
    pub key: &'static str,
    /// What it switches.
    pub description: &'static str,
    /// Its values and declared default.
    pub kind: FlagKind,
    /// Sent to the console.
    pub client_visible: bool,
}

/// The flags of this build.
///
/// A flag is never read inside an authorization decision: `flags.manage` must not be a way to open what a role
/// closes. A flag that opens a surface is declared off; one declared `default: true` has a comment at its
/// declaration that says why.
pub const REGISTRY: &[Flag] = &[];

impl Flag {
    /// The declared default.
    #[must_use]
    pub fn default_value(&self) -> FlagValue {
        match self.kind {
            FlagKind::Bool { default } => FlagValue::Bool(default),
            FlagKind::Variant { default, .. } => FlagValue::Variant(default.to_owned()),
        }
    }

    /// Whether `value` is one this flag may hold.
    #[must_use]
    pub fn accepts(&self, value: &FlagValue) -> bool {
        match (self.kind, value) {
            (FlagKind::Bool { .. }, FlagValue::Bool(_)) => true,
            (FlagKind::Variant { variants, .. }, FlagValue::Variant(v)) => {
                variants.contains(&v.as_str())
            }
            _ => false,
        }
    }

    /// The value in effect, from what was set, nearest first. A stored value the flag no longer accepts (the code
    /// changed its variants or its kind) is passed over.
    #[must_use]
    pub fn evaluate(
        &self,
        workspace_rule: Option<&FlagValue>,
        org_rule: Option<&FlagValue>,
        org_default: Option<&FlagValue>,
    ) -> FlagValue {
        [workspace_rule, org_rule, org_default]
            .into_iter()
            .flatten()
            .find(|v| self.accepts(v))
            .cloned()
            .unwrap_or_else(|| self.default_value())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THEME: Flag = Flag {
        key: "console.theme",
        description: "The console's theme.",
        kind: FlagKind::Variant {
            variants: &["light", "dark", "auto"],
            default: "auto",
        },
        client_visible: true,
    };

    fn v(s: &str) -> FlagValue {
        FlagValue::Variant(s.to_owned())
    }

    #[test]
    fn every_declared_flag_is_one_the_tables_take() {
        for (i, flag) in REGISTRY.iter().enumerate() {
            let key = flag.key;
            assert!((3..=64).contains(&key.len()), "{key}");
            assert!(
                key.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.".contains(&b)),
                "{key}"
            );
            assert!(REGISTRY.iter().skip(i + 1).all(|f| f.key != key), "{key}");
            assert!(flag.description.chars().count() <= 500, "{key}");
            assert!(flag.accepts(&flag.default_value()), "{key}");
        }
    }

    /// The sources under `dir` that name the flags' modules.
    fn readers(dir: &std::path::Path, found: &mut Vec<String>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.is_dir() {
                readers(&path, found)?;
            } else {
                let text = std::fs::read_to_string(&path)?;
                if text
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .any(|word| word == "flags")
                {
                    found.push(path.display().to_string());
                }
            }
        }
        Ok(())
    }

    #[test]
    fn no_authorization_decision_reads_a_flag() -> std::io::Result<()> {
        let access =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../krishiv-platform-access/src");
        let mut found = Vec::new();
        readers(&access, &mut found)?;
        assert_eq!(found, Vec::<String>::new());
        Ok(())
    }

    #[test]
    fn the_nearest_set_value_wins() {
        assert_eq!(THEME.evaluate(None, None, None), v("auto"));
        assert_eq!(THEME.evaluate(None, None, Some(&v("light"))), v("light"));
        assert_eq!(
            THEME.evaluate(None, Some(&v("dark")), Some(&v("light"))),
            v("dark")
        );
        assert_eq!(
            THEME.evaluate(Some(&v("light")), Some(&v("dark")), None),
            v("light")
        );
    }

    #[test]
    fn a_value_the_flag_no_longer_accepts_is_passed_over() {
        assert_eq!(
            THEME.evaluate(
                Some(&v("sepia")),
                Some(&FlagValue::Bool(true)),
                Some(&v("dark"))
            ),
            v("dark")
        );
    }

    #[test]
    fn values_are_read_as_json_booleans_and_strings() -> Result<(), serde_json::Error> {
        let on: FlagValue = serde_json::from_str("true")?;
        let dark: FlagValue = serde_json::from_str("\"dark\"")?;
        assert_eq!((on, dark), (FlagValue::Bool(true), v("dark")));
        Ok(())
    }
}
