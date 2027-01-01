// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What the access module knows about a foreign catalog, with no I/O.
//!
//! **Names, not ids.** A foreign schema or table has no row and no id, so a grant on one holds
//! `<catalog id>/<schema>` or `<catalog id>/<schema>/<table>` as its object id. A database name may hold `/`, so in
//! each name `%` is written `%25` and `/` is written `%2F`; nothing else changes and case is kept. The purge of a
//! catalog deletes every object id under `<catalog id>/`, which is these. [`ForeignObject`] is the one writer and
//! reader of the form.
//!
//! **`read.*` settings.** A connection holds them; a foreign catalog may repeat one only to make it stricter, and
//! [`check_catalog_setting`] decides that.

use std::fmt;

use uuid::Uuid;

/// A schema or a table of a foreign catalog, as a grant names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignObject {
    /// The foreign catalog.
    pub catalog: Uuid,
    /// The schema's name in the database.
    pub schema: String,
    /// The table's name, `None` for the schema itself.
    pub table: Option<String>,
}

impl ForeignObject {
    /// The object id a grant holds.
    #[must_use]
    pub fn object_id(&self) -> String {
        let mut id = format!("{}/{}", self.catalog, escape(&self.schema));
        if let Some(table) = &self.table {
            id.push('/');
            id.push_str(&escape(table));
        }
        id
    }

    /// Reads [`ForeignObject::object_id`] back. `None` for every other string, so that one object has one id: the
    /// catalog is a lower-case hyphenated UUID, a name is not empty, and `%` starts only `%25` or `%2F`.
    #[must_use]
    pub fn parse(object_id: &str) -> Option<Self> {
        let mut parts = object_id.split('/');
        let written = parts.next()?;
        let catalog = Uuid::try_parse(written).ok()?;
        if catalog.to_string() != written {
            return None;
        }
        let schema = unescape(parts.next()?)?;
        let table = match parts.next() {
            Some(part) => Some(unescape(part)?),
            None => None,
        };
        parts.next().is_none().then_some(Self {
            catalog,
            schema,
            table,
        })
    }
}

fn escape(name: &str) -> String {
    name.replace('%', "%25").replace('/', "%2F")
}

fn unescape(part: &str) -> Option<String> {
    let mut pieces = part.split('%');
    let mut name = pieces.next()?.to_owned();
    for piece in pieces {
        if let Some(rest) = piece.strip_prefix("25") {
            name.push('%');
            name.push_str(rest);
        } else {
            name.push('/');
            name.push_str(piece.strip_prefix("2F")?);
        }
    }
    (!name.is_empty()).then_some(name)
}

/// Why a `read.*` setting on a foreign catalog is refused. The text names the setting and, for a looser value, its
/// direction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingRefusal {
    /// No setting has the name.
    Unknown,
    /// The setting is the connection's alone.
    ConnectionOnly,
    /// The value is not one the setting takes.
    BadValue,
    /// The value is looser than the connection's; the field says what stricter means.
    Looser(&'static str),
}

impl fmt::Display for SettingRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("is not a setting"),
            Self::ConnectionOnly => f.write_str("is set on the connection only"),
            Self::BadValue => f.write_str("has a value the setting does not take"),
            Self::Looser(stricter) => {
                write!(f, "may only be stricter than the connection's: {stricter}")
            }
        }
    }
}

/// Which values of a setting are stricter than others.
#[derive(Clone, Copy)]
enum Rule {
    /// A whole number of at least 1; a lower one is stricter.
    Lower { default: u64 },
    /// A whole number; a higher one is stricter.
    Higher { default: u64 },
    /// Two words: a catalog may set `strict` only, whatever the connection holds.
    Word {
        strict: &'static str,
        loose: &'static str,
        refused: &'static str,
    },
}

fn rule(name: &str) -> Result<Rule, SettingRefusal> {
    Ok(match name {
        "read.statement_timeout_seconds" => Rule::Lower { default: 300 },
        "read.max_estimated_rows" => Rule::Lower {
            default: 10_000_000,
        },
        "read.parallel_min_rows" => Rule::Higher { default: 1_000_000 },
        "read.parallel_on_primary" => Rule::Word {
            strict: "false",
            loose: "true",
            refused: "a catalog may set false only",
        },
        "read.large_scan_hint" => Rule::Word {
            strict: "managers",
            loose: "everyone",
            refused: "a catalog may set managers only",
        },
        "read.max_sessions" | "read.read_only" | "read.replica_host" => {
            return Err(SettingRefusal::ConnectionOnly);
        }
        _ => return Err(SettingRefusal::Unknown),
    })
}

/// A whole number written with digits only.
fn number(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse().ok())
        .flatten()
}

/// Whether a foreign catalog may set `name` to `value` when its connection holds `connection` for it (`None`: the
/// setting's default). An equal value is allowed. A `read.*` value the connection holds that the setting does not
/// take counts as the default.
///
/// # Errors
/// [`SettingRefusal`].
pub fn check_catalog_setting(
    name: &str,
    value: &str,
    connection: Option<&str>,
) -> Result<(), SettingRefusal> {
    match rule(name)? {
        Rule::Lower { default } => {
            let set = number(value)
                .filter(|n| *n >= 1)
                .ok_or(SettingRefusal::BadValue)?;
            let held = connection.and_then(number).unwrap_or(default);
            (set <= held)
                .then_some(())
                .ok_or(SettingRefusal::Looser("lower is stricter"))
        }
        Rule::Higher { default } => {
            let set = number(value).ok_or(SettingRefusal::BadValue)?;
            let held = connection.and_then(number).unwrap_or(default);
            (set >= held)
                .then_some(())
                .ok_or(SettingRefusal::Looser("higher is stricter"))
        }
        Rule::Word {
            strict,
            loose,
            refused,
        } => {
            if value == strict {
                Ok(())
            } else if value == loose {
                Err(SettingRefusal::Looser(refused))
            } else {
                Err(SettingRefusal::BadValue)
            }
        }
    }
}
