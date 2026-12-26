// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a connection may say. Each kind has a [`Manifest`]: its options, with their defaults and limits, and the
//! secrets it needs. A new kind is a new manifest; the routes and the table stay as they are.
//!
//! No problem that this module reports quotes a value: a person can paste a password into the wrong field.

use std::net::Ipv6Addr;

use krishiv_platform_types::{ApiError, FieldProblem};
use serde_json::{Map, Value};

use crate::names::{Name, NameLevel};

/// The options of a connection, by name. Only the ones that somebody set.
pub type Options = Map<String, Value>;

/// One kind of connection.
#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The kind, as the API names it.
    pub kind: &'static str,
    /// The options that it takes.
    pub options: &'static [OptionField],
    /// The slot of the secret that signs it in.
    pub secret_slot: &'static str,
    /// The options that a caller with `USE` alone sees: which database this is, and not how it is read.
    pub open: &'static [&'static str],
}

/// One option of a kind.
#[derive(Debug, PartialEq, Eq)]
pub struct OptionField {
    /// Its name.
    pub name: &'static str,
    /// What it holds.
    pub kind: OptionKind,
    /// What an option that is not set means.
    pub unset: Unset,
    /// Whether the stored password goes somewhere else, or goes there less safely, when this option changes. Such a
    /// change needs `READ` on the secret.
    pub moves_secret: bool,
}

/// What an option holds.
#[derive(Debug, PartialEq, Eq)]
pub enum OptionKind {
    /// The name or the address of a machine, with no port.
    Host,
    /// One line of text of at most so many characters.
    Text(usize),
    /// A whole number from the first to the second.
    Number(i64, i64),
    /// One of these words.
    Choice(&'static [&'static str]),
    /// `true` or `false`.
    Flag,
    /// Always `true`: a client may say so, and may not say otherwise.
    AlwaysOn,
}

/// What an option that is not set means.
#[derive(Debug, PartialEq, Eq)]
pub enum Unset {
    /// The request is refused.
    Required,
    /// There is none.
    Absent,
    /// This number.
    Number(i64),
    /// This word.
    Word(&'static str),
    /// This flag.
    Flag(bool),
}

const fn option(name: &'static str, kind: OptionKind, unset: Unset) -> OptionField {
    OptionField {
        name,
        kind,
        unset,
        moves_secret: false,
    }
}

const fn moving(name: &'static str, kind: OptionKind, unset: Unset) -> OptionField {
    OptionField {
        name,
        kind,
        unset,
        moves_secret: true,
    }
}

/// PostgreSQL limits a name to 63 bytes in its usual build; other builds allow more.
const MAX_PG_NAME: usize = 255;
const MAX_HOST: usize = 253;
const MAX_ROWS: i64 = 1_000_000_000_000;

/// PostgreSQL, and the databases that speak its protocol.
pub static POSTGRES: Manifest = Manifest {
    kind: "postgres",
    options: &[
        moving("host", OptionKind::Host, Unset::Required),
        moving("port", OptionKind::Number(1, 65_535), Unset::Number(5432)),
        option("database", OptionKind::Text(MAX_PG_NAME), Unset::Required),
        option("user", OptionKind::Text(MAX_PG_NAME), Unset::Required),
        moving(
            "tls",
            OptionKind::Choice(&["verify-full", "verify-ca"]),
            Unset::Word("verify-full"),
        ),
        option(
            "read.max_sessions",
            OptionKind::Number(1, 64),
            Unset::Number(4),
        ),
        option(
            "read.statement_timeout_seconds",
            OptionKind::Number(1, 86_400),
            Unset::Number(300),
        ),
        option("read.read_only", OptionKind::AlwaysOn, Unset::Flag(true)),
        moving("read.replica_host", OptionKind::Host, Unset::Absent),
        option(
            "read.max_estimated_rows",
            OptionKind::Number(1, MAX_ROWS),
            Unset::Number(10_000_000),
        ),
        option(
            "read.parallel_min_rows",
            OptionKind::Number(1, MAX_ROWS),
            Unset::Number(1_000_000),
        ),
        option(
            "read.parallel_on_primary",
            OptionKind::Flag,
            Unset::Flag(false),
        ),
        option(
            "read.large_scan_hint",
            OptionKind::Choice(&["managers", "everyone"]),
            Unset::Word("managers"),
        ),
    ],
    secret_slot: "password",
    open: &["host", "port", "database"],
};

/// The kinds of this release.
static MANIFESTS: &[&Manifest] = &[&POSTGRES];

impl Manifest {
    /// The manifest of a kind.
    #[must_use]
    pub fn of(kind: &str) -> Option<&'static Self> {
        MANIFESTS.iter().copied().find(|m| m.kind == kind)
    }

    /// `given` laid over `old`: an option that is given replaces the old one, `null` puts it back to its default, and
    /// the others stay. Every problem is reported, each on its own option.
    fn merged(&self, old: &Options, given: Options, problems: &mut Vec<FieldProblem>) -> Options {
        let mut options = old.clone();
        for (name, value) in given {
            let Some(field) = self.options.iter().find(|f| f.name == name) else {
                // The name is the client's text, so it is not quoted either.
                problems.push(problem(
                    "options",
                    &format!(
                        "A connection of kind {} has these options only: {}.",
                        self.kind,
                        self.names()
                    ),
                ));
                continue;
            };
            if value.is_null() {
                options.remove(field.name);
                continue;
            }
            match field.kind.read(value) {
                Ok(value) => {
                    options.insert(name, value);
                }
                Err(text) => problems.push(problem(&format!("options.{}", field.name), &text)),
            }
        }
        for field in self.options {
            let named = format!("options.{}", field.name);
            if field.unset == Unset::Required
                && !options.contains_key(field.name)
                && !problems.iter().any(|p| p.field == named)
            {
                problems.push(problem(&named, "It is required."));
            }
        }
        options
    }

    fn names(&self) -> String {
        let names: Vec<&str> = self.options.iter().map(|f| f.name).collect();
        names.join(", ")
    }

    /// The options as answers show them: the ones that were set, and the defaults of the others. Without `all`, only
    /// the ones that say which database this is.
    #[must_use]
    pub fn answered(&self, set: &Options, all: bool) -> Options {
        self.options
            .iter()
            .filter(|f| all || self.open.contains(&f.name))
            .map(|f| (f.name.to_owned(), f.value(set)))
            .collect()
    }

    /// Whether `new` sends the password elsewhere than `old`, or less safely.
    #[must_use]
    pub fn moves_secret(&self, old: &Options, new: &Options) -> bool {
        self.options
            .iter()
            .any(|f| f.moves_secret && f.value(old) != f.value(new))
    }

    /// Which database the options name: the host, the port and the database. Two ways to write one host are one.
    #[must_use]
    pub fn address(&self, set: &Options) -> String {
        let value = |name| {
            let field = self.options.iter().find(|f| f.name == name);
            field.map_or(Value::Null, |f| f.value(set))
        };
        let text = |value: Value| value.as_str().unwrap_or_default().to_owned();
        let (host, database) = (text(value("host")), text(value("database")));
        format!("address:{host}:{}/{database}", value("port"))
    }
}

impl OptionField {
    /// The option's value in `set`, or its default.
    fn value(&self, set: &Options) -> Value {
        if let Some(value) = set.get(self.name) {
            return value.clone();
        }
        match self.unset {
            Unset::Required | Unset::Absent => Value::Null,
            Unset::Number(n) => n.into(),
            Unset::Word(word) => word.into(),
            Unset::Flag(flag) => flag.into(),
        }
    }
}

impl OptionKind {
    /// The value as it is stored, or what is wrong with it.
    fn read(&self, value: Value) -> Result<Value, String> {
        match self {
            Self::Host => {
                let host = value.as_str().and_then(canonical_host);
                host.map(Value::String).ok_or_else(|| {
                    "It must be a host name or an IP address, with no scheme, user or port."
                        .to_owned()
                })
            }
            Self::Text(max) => match value.as_str() {
                Some(text)
                    if !text.trim().is_empty()
                        && text.chars().count() <= *max
                        && !text.chars().any(char::is_control) =>
                {
                    Ok(value)
                }
                _ => Err(format!("It must be one line of 1 to {max} characters.")),
            },
            Self::Number(min, max) => match value.as_i64() {
                Some(n) if (*min..=*max).contains(&n) => Ok(value),
                _ => Err(format!("It must be a whole number from {min} to {max}.")),
            },
            Self::Choice(words) => match value.as_str() {
                Some(word) if words.contains(&word) => Ok(value),
                _ => Err(format!("It must be one of: {}.", words.join(", "))),
            },
            Self::Flag => match value {
                Value::Bool(_) => Ok(value),
                _ => Err("It must be true or false.".to_owned()),
            },
            Self::AlwaysOn => match value {
                Value::Bool(true) => Ok(value),
                _ => Err("It is always true: a connection reads and does not write.".to_owned()),
            },
        }
    }
}

/// A host in the one form that is stored: lower case, with no dot at its end, an IPv6 address with no brackets.
fn canonical_host(host: &str) -> Option<String> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if let Ok(address) = bare.parse::<Ipv6Addr>() {
        return Some(address.to_string());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    let label = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    };
    (name.len() <= MAX_HOST && name.split('.').all(label)).then(|| name.to_ascii_lowercase())
}

fn problem(field: &str, problem: &str) -> FieldProblem {
    FieldProblem {
        field: field.to_owned(),
        problem: problem.to_owned(),
    }
}

fn refused(problems: Vec<FieldProblem>) -> Result<(), ApiError> {
    if problems.is_empty() {
        return Ok(());
    }
    Err(ApiError::invalid_fields(
        "The request has a field that cannot be used.",
        problems,
    ))
}

/// The checked parts of a connection that need no database.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    /// The name, as written.
    pub name: String,
    /// The name's key.
    pub name_key: String,
    /// The kind.
    pub manifest: &'static Manifest,
    /// The options that are set.
    pub options: Options,
}

fn named(name: &str, problems: &mut Vec<FieldProblem>) -> Option<Name> {
    Name::new(NameLevel::Object, name)
        .map_err(|e| problems.push(problem("name", &e.to_string())))
        .ok()
}

/// A new connection, checked.
///
/// # Errors
/// `400` with every field that cannot be used.
pub fn new(name: &str, kind: &str, options: Options) -> Result<Checked, ApiError> {
    let mut problems = Vec::new();
    let name = named(name, &mut problems);
    let manifest = Manifest::of(kind);
    let options = match manifest {
        Some(manifest) => manifest.merged(&Options::new(), options, &mut problems),
        None => {
            let kinds: Vec<&str> = MANIFESTS.iter().map(|m| m.kind).collect();
            let text = format!("It must be one of: {}.", kinds.join(", "));
            problems.push(problem("kind", &text));
            options
        }
    };
    match (name, manifest) {
        (Some(name), Some(manifest)) if problems.is_empty() => Ok(Checked {
            name: name.name,
            name_key: name.key,
            manifest,
            options,
        }),
        _ => Err(ApiError::invalid_fields(
            "The request has a field that cannot be used.",
            problems,
        )),
    }
}

/// `old` with the changes of a request, checked.
///
/// # Errors
/// `400` with every field that cannot be used.
pub fn changed(
    old: Checked,
    name: Option<&str>,
    options: Option<Options>,
) -> Result<Checked, ApiError> {
    let mut problems = Vec::new();
    let mut next = old;
    if let Some(name) = name
        && let Some(name) = named(name, &mut problems)
    {
        (next.name, next.name_key) = (name.name, name.key);
    }
    if let Some(options) = options {
        next.options = next.manifest.merged(&next.options, options, &mut problems);
    }
    refused(problems)?;
    Ok(next)
}

#[cfg(test)]
mod tests {
    use krishiv_platform_types::{ErrorDetails, SupportId};
    use serde_json::json;

    use super::*;

    fn options(value: Value) -> Options {
        match value {
            Value::Object(map) => map,
            _ => Options::new(),
        }
    }

    fn orders() -> Options {
        options(json!({"host": "DB.example.com.", "database": "orders", "user": "reader"}))
    }

    fn problems<T>(checked: Result<T, ApiError>) -> Vec<FieldProblem> {
        let support =
            SupportId::from_bytes([0x11; 16]).unwrap_or_else(|_| unreachable!("not zero"));
        match checked
            .err()
            .map(|e| e.into_envelope(support).error.details)
        {
            Some(Some(ErrorDetails::Fields(fields))) => fields,
            _ => Vec::new(),
        }
    }

    #[test]
    fn a_host_has_one_form_and_carries_nothing_else() {
        for (written, stored) in [
            ("DB.Example.com.", "db.example.com"),
            ("10.0.0.7", "10.0.0.7"),
            ("[2001:DB8::1]", "2001:db8::1"),
            ("2001:db8:0::1", "2001:db8::1"),
            ("orders_db", "orders_db"),
        ] {
            assert_eq!(
                canonical_host(written).as_deref(),
                Some(stored),
                "{written}"
            );
        }
        for refused in [
            "",
            ".",
            "db example.com",
            " db.example.com",
            "db.example.com:5432",
            "postgres://db.example.com",
            "reader:pw@db.example.com",
            "db.example.com/orders",
            "db?sslmode=disable",
            "one.example.com,two.example.com",
            "/var/run/postgresql",
            "-db.example.com",
            "db..example.com",
        ] {
            assert_eq!(canonical_host(refused), None, "{refused}");
        }
    }

    #[test]
    fn answers_show_the_defaults_and_the_row_only_what_was_set() -> Result<(), ApiError> {
        let made = new("Orders", "postgres", orders())?;
        assert_eq!(made.options.len(), 3);
        let open = made.manifest.answered(&made.options, false);
        assert_eq!(
            Value::Object(open),
            json!({"host": "db.example.com", "port": 5432, "database": "orders"})
        );
        let shown = made.manifest.answered(&made.options, true);
        assert_eq!(
            Value::Object(shown),
            json!({
                "host": "db.example.com", "port": 5432, "database": "orders", "user": "reader",
                "tls": "verify-full", "read.max_sessions": 4, "read.statement_timeout_seconds": 300,
                "read.read_only": true, "read.replica_host": null, "read.max_estimated_rows": 10_000_000,
                "read.parallel_min_rows": 1_000_000, "read.parallel_on_primary": false,
                "read.large_scan_hint": "managers",
            })
        );
        assert_eq!(
            made.manifest.address(&made.options),
            "address:db.example.com:5432/orders"
        );
        Ok(())
    }

    #[test]
    fn every_problem_is_told_and_none_quotes_a_value() {
        let secret = "hunter2-in-the-wrong-field";
        let found = problems(new(
            "Orders",
            "postgres",
            options(json!({
                "host": format!("{secret}@db"), "port": 0, "tls": secret, "read.read_only": false,
                "read.max_sessions": 65, "database": "", "password": secret, secret: 1,
            })),
        ));
        let fields: Vec<&str> = found.iter().map(|p| p.field.as_str()).collect();
        for field in [
            "options.host",
            "options.port",
            "options.tls",
            "options.read.read_only",
            "options.read.max_sessions",
            "options.database",
            "options.user",
            "options",
        ] {
            assert!(fields.contains(&field), "{field} in {fields:?}");
        }
        assert_eq!(fields.iter().filter(|f| **f == "options.host").count(), 1);
        assert!(!format!("{found:?}").contains(secret));
        assert_eq!(problems(new("Orders", secret, orders())).len(), 1);
        assert!(!format!("{:?}", problems(new("O", secret, orders()))).contains(secret));
    }

    #[test]
    fn a_change_keeps_what_it_does_not_name() -> Result<(), ApiError> {
        let mut given = orders();
        given.insert("port".to_owned(), 6432.into());
        let next = changed(
            new("Orders", "postgres", given)?,
            None,
            Some(options(json!({"port": null, "user": "etl"}))),
        )?;
        assert_eq!(
            Value::Object(next.options.clone()),
            json!({"host": "db.example.com", "database": "orders", "user": "etl"})
        );
        let found = problems(changed(next, None, Some(options(json!({"host": null})))));
        assert_eq!(found.len(), 1);
        Ok(())
    }

    #[test]
    fn only_a_change_of_where_the_password_goes_moves_it() -> Result<(), ApiError> {
        let old = new("Orders", "postgres", orders())?.options;
        for (change, moves) in [
            (json!({"host": "db.example.com"}), false),
            (json!({"port": 5432}), false),
            (json!({"tls": "verify-full"}), false),
            (json!({"user": "etl", "database": "other"}), false),
            (json!({"read.max_sessions": 8}), false),
            (json!({"host": "evil.example.com"}), true),
            (json!({"port": 5433}), true),
            (json!({"tls": "verify-ca"}), true),
            (json!({"read.replica_host": "evil.example.com"}), true),
        ] {
            let text = change.to_string();
            let next = changed(
                new("Orders", "postgres", orders())?,
                None,
                Some(options(change)),
            )?;
            assert_eq!(POSTGRES.moves_secret(&old, &next.options), moves, "{text}");
        }
        Ok(())
    }

    fn refused_fields(extra: serde_json::Value) -> Vec<String> {
        let mut all = serde_json::json!({
            "host": "db.example.com", "database": "orders", "user": "reader",
        });
        if let (Some(all), Some(extra)) = (all.as_object_mut(), extra.as_object()) {
            all.extend(extra.clone());
        }
        match new("Orders", "postgres", options(all)) {
            Ok(_) => Vec::new(),
            refused => problems(refused).into_iter().map(|p| p.field).collect(),
        }
    }

    #[test]
    fn a_value_of_the_wrong_shape_is_refused_on_its_own_field() {
        let long = "a".repeat(MAX_PG_NAME + 1);
        let label = "a".repeat(64);
        let host = vec!["a".repeat(63); 4].join(".");
        for (extra, field) in [
            (json!({"database": long}), "options.database"),
            (json!({"database": "or\nders"}), "options.database"),
            (json!({"user": "   "}), "options.user"),
            (json!({"user": 7}), "options.user"),
            (json!({"port": "5432"}), "options.port"),
            (json!({"port": 54.32}), "options.port"),
            (
                json!({"read.parallel_on_primary": "yes"}),
                "options.read.parallel_on_primary",
            ),
            (json!({"host": label}), "options.host"),
            (json!({"host": host}), "options.host"),
            (json!({"host": "db-.example.com"}), "options.host"),
        ] {
            assert_eq!(refused_fields(extra.clone()), [field], "{extra}");
        }
        assert_eq!(
            refused_fields(json!({
                "tls": "verify-ca",
                "read.read_only": true,
                "read.large_scan_hint": "everyone",
                "read.parallel_on_primary": true,
            })),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_change_takes_a_new_name_only_when_it_can_be_used() {
        let old = || {
            new("Orders", "postgres", orders())
                .unwrap_or_else(|_| unreachable!("a usable connection"))
        };
        let next =
            changed(old(), Some("Sales"), None).unwrap_or_else(|_| unreachable!("a usable name"));
        assert_eq!(
            (next.name.as_str(), next.name_key.as_str()),
            ("Sales", "sales")
        );
        assert_eq!(next.options, old().options);
        let found = problems(changed(old(), Some(""), None));
        assert_eq!(
            found.iter().map(|p| p.field.as_str()).collect::<Vec<_>>(),
            ["name"]
        );
        let found = problems(new("", "postgres", orders()));
        assert_eq!(
            found.iter().map(|p| p.field.as_str()).collect::<Vec<_>>(),
            ["name"]
        );
    }
}
