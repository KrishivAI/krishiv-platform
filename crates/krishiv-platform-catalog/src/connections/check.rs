// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a connection may say. Each kind has a [`Manifest`]: its options, with their defaults and limits, and the
//! secrets it needs. A new kind is a new manifest; the routes and the table stay as they are.
//!
//! No problem that this module reports quotes a value: a person can paste a password into the wrong field.

use std::collections::{BTreeMap, BTreeSet};
use std::net::Ipv6Addr;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use krishiv_platform_types::{ApiError, FieldProblem};
use serde_json::{Map, Value};
use url::{Host, Url};

use crate::names::{Name, NameLevel};

/// The options of a connection, by name. Only the ones that somebody set.
pub type Options = Map<String, Value>;

/// The secrets that a request names, by slot: the full name of each, or `None` for a slot that it empties.
pub type SecretNames = BTreeMap<&'static str, Option<String>>;

/// One kind of connection.
#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The kind, as the API names it.
    pub kind: &'static str,
    /// The version of this manifest. It goes up when a client that knows the older one would send something wrong. A
    /// new optional field or slot leaves the stored connections as they are.
    pub version: u32,
    /// The options that it takes.
    pub options: &'static [OptionField],
    /// The secrets that it takes, by slot.
    pub secrets: &'static [SecretSlot],
    /// The ways to load a table that the kind has. Whether one table can be loaded so is known per table.
    pub modes: &'static [&'static str],
    /// The checks that a test of a connection of this kind makes, in their order.
    pub checks: &'static [&'static str],
    /// The options that a caller with `USE` alone sees: which database this is, and not how it is read.
    pub open: &'static [&'static str],
    /// What a foreign catalog on a connection of this kind shows.
    pub holds: Holds,
}

/// What a server of a kind has that a foreign catalog can show. A kind with anything can be tested too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holds {
    /// Nothing: no catalog can be on it.
    Nothing,
    /// Databases with schemas. A catalog names its database, and some schemas are the server's own.
    Databases,
    /// Namespaces, each of which is a schema. The connection says which catalog of the server it is.
    Namespaces,
}

/// A place for one secret of a kind. A connection holds which secret is in it, and never the secret's value.
#[derive(Debug, PartialEq, Eq)]
pub struct SecretSlot {
    /// Its name.
    pub name: &'static str,
    /// Whether a connection must have a secret here.
    pub required: bool,
    /// Whether it signs in as the role that follows changes, which only an update that follows changes may have (see
    /// [`super::binding`]).
    pub follows_changes: bool,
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
    /// Whether the stored secrets go somewhere else, or go there less safely, when this option changes. Such a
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
    /// A list of `host:port` servers, with commas between them.
    Servers,
    /// One or more certificates as PEM, of at most [`MAX_CERTIFICATES`] bytes. They are public, and shown.
    Certificates,
    /// The `https` address of a service, of at most [`MAX_URL`] characters, with no user, password, query or fragment.
    Url,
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
pub(super) const MAX_HOST: usize = 253;
pub(super) const MAX_URL: usize = 1024;
/// The longest name of a warehouse, a client or a scope.
const MAX_ICEBERG_TEXT: usize = 1024;
const MAX_ROWS: i64 = 1_000_000_000_000;
/// How many brokers one connection may name: a client needs only a few to find the rest.
pub(super) const MAX_SERVERS: usize = 16;

/// The most bytes of the certificates of one connection.
pub(super) const MAX_CERTIFICATES: usize = 64 * 1024;

/// The option for how a server's certificate is checked, its value that checks the authority alone, and the option
/// with the authorities, without which that value trusts nobody.
const TLS: &str = "tls";
const VERIFY_CA: &str = "verify-ca";
pub(super) const TLS_CA: &str = "tls_ca";

/// The option for how a client signs in to an Iceberg REST catalog, its two values, and the options that only the
/// second one has.
pub(super) const AUTH: &str = "auth";
const BEARER: &str = "bearer";
pub(super) const OAUTH2: &str = "oauth2_client_credentials";
const OF_OAUTH2: [&str; 3] = ["client_id", "scope", "token_uri"];

/// A catalog that speaks the Iceberg REST protocol, always over TLS. Its namespaces and tables can be browsed; nothing
/// reads or writes their data.
pub static ICEBERG_REST: Manifest = Manifest {
    kind: "iceberg_rest",
    version: 1,
    options: &[
        // The address before `/v1`.
        moving("uri", OptionKind::Url, Unset::Required),
        option(
            "warehouse",
            OptionKind::Text(MAX_ICEBERG_TEXT),
            Unset::Absent,
        ),
        // A client's secret that becomes a bearer token goes to the catalog and not to the token server.
        moving(
            AUTH,
            OptionKind::Choice(&[BEARER, OAUTH2]),
            Unset::Word(BEARER),
        ),
        option(
            "client_id",
            OptionKind::Text(MAX_ICEBERG_TEXT),
            Unset::Absent,
        ),
        option("scope", OptionKind::Text(MAX_ICEBERG_TEXT), Unset::Absent),
        // Without it, the catalog's own `v1/oauth/tokens`.
        moving("token_uri", OptionKind::Url, Unset::Absent),
        moving(TLS_CA, OptionKind::Certificates, Unset::Absent),
    ],
    // The bearer token, or the client's secret.
    secrets: &[SecretSlot {
        name: "credential",
        required: true,
        follows_changes: false,
    }],
    modes: &[],
    checks: &["reach", "tls", "login", "catalog"],
    open: &["uri", "warehouse"],
    holds: Holds::Namespaces,
};

/// A Kafka cluster, always over TLS with a SASL login.
///
/// Provisional: the engine exports no Kafka manifest yet, and the design names no fields.
pub static KAFKA: Manifest = Manifest {
    kind: "kafka",
    version: 1,
    options: &[
        moving("bootstrap_servers", OptionKind::Servers, Unset::Required),
        moving(
            "sasl_mechanism",
            OptionKind::Choice(&["SCRAM-SHA-512", "SCRAM-SHA-256", "PLAIN"]),
            Unset::Word("SCRAM-SHA-512"),
        ),
        option("user", OptionKind::Text(MAX_PG_NAME), Unset::Required),
    ],
    secrets: &[SecretSlot {
        name: "password",
        required: true,
        follows_changes: false,
    }],
    modes: &["append"],
    checks: &["reach", "tls", "login"],
    open: &["bootstrap_servers"],
    holds: Holds::Nothing,
};

/// PostgreSQL, and the databases that speak its protocol.
pub static POSTGRES: Manifest = Manifest {
    kind: "postgres",
    version: 1,
    options: &[
        moving("host", OptionKind::Host, Unset::Required),
        moving("port", OptionKind::Number(1, 65_535), Unset::Number(5432)),
        option("database", OptionKind::Text(MAX_PG_NAME), Unset::Required),
        option("user", OptionKind::Text(MAX_PG_NAME), Unset::Required),
        moving(
            TLS,
            OptionKind::Choice(&["verify-full", VERIFY_CA]),
            Unset::Word("verify-full"),
        ),
        moving(TLS_CA, OptionKind::Certificates, Unset::Absent),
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
    secrets: &[
        SecretSlot {
            name: "password",
            required: true,
            follows_changes: false,
        },
        // The password of the role that follows changes. That role may drop any replication slot of the server, so it
        // is never the one that queries and batch loads sign in with.
        SecretSlot {
            name: "replication_password",
            required: false,
            follows_changes: true,
        },
    ],
    modes: &["full", "append", "merge", "cdc"],
    checks: &[
        "reach",
        "tls",
        "login",
        "database",
        "read_tables",
        "cdc_setup",
    ],
    open: &["host", "port", "database"],
    holds: Holds::Databases,
};

/// The kinds of this release.
static MANIFESTS: &[&Manifest] = &[&ICEBERG_REST, &KAFKA, &POSTGRES];

/// The manifests of this release, in the order of their kinds.
#[must_use]
pub fn manifests() -> &'static [&'static Manifest] {
    MANIFESTS
}

impl Manifest {
    /// The manifest of a kind.
    #[must_use]
    pub fn of(kind: &str) -> Option<&'static Self> {
        MANIFESTS.iter().copied().find(|m| m.kind == kind)
    }

    /// `given` laid over `old`: an option that is given replaces the old one, `null` puts it back to its default, and
    /// the others stay. Every problem is reported, each on its own option.
    /// `given` is read here and not by the request's type, because a refusal of that type quotes what it was given,
    /// and a person can send a connection string with the password in it.
    fn merged(&self, old: &Options, given: Value, problems: &mut Vec<FieldProblem>) -> Options {
        let mut options = old.clone();
        let Value::Object(given) = given else {
            let text = format!(
                "It must be an object with the options of the connection, not a connection string. The options are: \
                 {}.",
                self.names()
            );
            problems.push(problem("options", &text));
            return options;
        };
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
        // Anybody can have a certificate from a public authority, so without the host's name one proves nothing.
        let named = format!("options.{TLS_CA}");
        if options.get(TLS).is_some_and(|tls| tls == VERIFY_CA)
            && !options.contains_key(TLS_CA)
            && !problems.iter().any(|p| p.field == named)
        {
            let text = "It is required with `verify-ca`: the certificate of the authority that signed the server's.";
            problems.push(problem(&named, text));
        }
        if self.options.iter().any(|f| f.name == AUTH) {
            signs_in(&options, problems);
        }
        options
    }

    /// The secrets that `given` names. A new connection needs every required slot; a change may leave any slot out.
    /// `given` is read here and not by the request's type, because a refusal of that type quotes what it was given,
    /// and a person can send the password itself.
    fn secrets(&self, given: &Value, new: bool, problems: &mut Vec<FieldProblem>) -> SecretNames {
        let slots: Vec<&str> = self.secrets.iter().map(|s| s.name).collect();
        let Some(given) = given.as_object() else {
            let text = format!(
                "It must be an object with the full name of a secret for each slot, not the secret's value. The \
                 slots are: {}.",
                slots.join(", ")
            );
            problems.push(problem("secret_refs", &text));
            return SecretNames::new();
        };
        if given.keys().any(|name| !slots.contains(&name.as_str())) {
            let text = format!(
                "A connection of kind {} has these secrets only: {}.",
                self.kind,
                slots.join(", ")
            );
            problems.push(problem("secret_refs", &text));
        }
        let mut names = SecretNames::new();
        for slot in self.secrets {
            let text = match given.get(slot.name) {
                None if new && slot.required => "It is required.",
                None => continue,
                Some(Value::Null) if slot.required => {
                    "It is required: it can be replaced and not removed."
                }
                Some(Value::Null) => {
                    names.insert(slot.name, None);
                    continue;
                }
                Some(Value::String(name)) => {
                    names.insert(slot.name, Some(name.clone()));
                    continue;
                }
                Some(_) => "It must be the full name of a secret, as text.",
            };
            problems.push(problem(&format!("secret_refs.{}", slot.name), text));
        }
        names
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

    /// Whether `new` sends the connection's secrets elsewhere than `old`, or less safely.
    #[must_use]
    pub fn moves_secret(&self, old: &Options, new: &Options) -> bool {
        self.options
            .iter()
            .any(|f| f.moves_secret && f.value(old) != f.value(new))
    }

    /// Which server the options name: the brokers, the catalog's address and warehouse, or the host, the port and the
    /// database.
    /// Two ways to write one host are one.
    #[must_use]
    pub fn address(&self, set: &Options) -> String {
        let value = |name| {
            let field = self.options.iter().find(|f| f.name == name);
            field.map_or(Value::Null, |f| f.value(set))
        };
        let text = |value: Value| value.as_str().unwrap_or_default().to_owned();
        if let Some(field) = self.options.iter().find(|f| f.kind == OptionKind::Servers) {
            return format!("address:{}", text(field.value(set)));
        }
        if self.holds == Holds::Namespaces {
            let (uri, warehouse) = (text(value("uri")), text(value("warehouse")));
            // An address has no space.
            return format!("address:{uri} {warehouse}");
        }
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
            Self::Servers => {
                let servers = value.as_str().and_then(canonical_servers);
                servers.map(Value::String).ok_or_else(|| {
                    format!("It must be 1 to {MAX_SERVERS} servers as host:port, with commas between them.")
                })
            }
            Self::Certificates => {
                let pem = value.as_str().and_then(canonical_certificates);
                pem.map(Value::String).ok_or_else(|| {
                    format!(
                        "It must be one or more certificates as PEM and nothing else, of at most {} KiB. A private \
                         key does not belong here.",
                        MAX_CERTIFICATES / 1024
                    )
                })
            }
            Self::Url => {
                let url = value.as_str().and_then(canonical_url);
                url.map(Value::String).ok_or_else(|| {
                    format!(
                        "It must be an `https` address of at most {MAX_URL} characters, with no user, password, query \
                         or fragment."
                    )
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

/// How an Iceberg REST catalog is signed in to: a client has a name, and a token has none of a client's options.
fn signs_in(options: &Options, problems: &mut Vec<FieldProblem>) {
    let client = options.get(AUTH).is_some_and(|auth| auth == OAUTH2);
    let mut add = |name: &str, text: &str| {
        let named = format!("options.{name}");
        if !problems.iter().any(|p| p.field == named) {
            problems.push(problem(&named, text));
        }
    };
    if client {
        if !options.contains_key("client_id") {
            add(
                "client_id",
                "It is required with `oauth2_client_credentials`.",
            );
        }
        return;
    }
    for name in OF_OAUTH2 {
        if options.contains_key(name) {
            add(
                name,
                "It belongs to `auth` = `oauth2_client_credentials` only. Set that, or set this to null.",
            );
        }
    }
}

/// An address in the one spelling that is stored: the host in lower case, no usual port and no `/` at its end.
fn canonical_url(text: &str) -> Option<String> {
    // The parser drops what it finds around an address and inside it; what was written is then not what is used.
    if text.len() > MAX_URL || text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    let plain = url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        // `user@` with an empty user, `\\` for `/`: the parser forgives both.
        && !text.contains(['@', '\\']);
    let host = match url.host()? {
        Host::Domain(name) => canonical_host(name)?,
        Host::Ipv4(address) => address.to_string(),
        Host::Ipv6(address) => format!("[{address}]"),
    };
    let port = url
        .port()
        .map_or_else(String::new, |port| format!(":{port}"));
    let path = url.path().trim_end_matches('/');
    let all = format!("https://{host}{port}{path}");
    (plain && url.port() != Some(0) && all.len() <= MAX_URL).then_some(all)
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

/// The servers in one spelling: sorted, each once. An IPv6 address needs its brackets.
fn canonical_servers(list: &str) -> Option<String> {
    let server = |written: &str| {
        let (host, port) = written.trim().rsplit_once(':')?;
        let port: u16 = port.parse().ok().filter(|port| *port > 0)?;
        let bracketed = host.starts_with('[');
        let host = canonical_host(host)?;
        match (host.contains(':'), bracketed) {
            (true, true) => Some(format!("[{host}]:{port}")),
            (true, false) => None,
            (false, _) => Some(format!("{host}:{port}")),
        }
    };
    let servers: BTreeSet<String> = list.split(',').map(server).collect::<Option<_>>()?;
    (servers.len() <= MAX_SERVERS).then(|| Vec::from_iter(servers).join(","))
}

/// The certificates in one spelling: each between its two lines, with no text around them. `None` for anything else,
/// so that a file which holds a private key too is refused whole.
fn canonical_certificates(pem: &str) -> Option<String> {
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    if pem.len() > MAX_CERTIFICATES {
        return None;
    }
    let mut all = String::with_capacity(pem.len());
    let mut lines = pem.lines().map(str::trim).filter(|line| !line.is_empty());
    while let Some(line) = lines.next() {
        if line != BEGIN {
            return None;
        }
        let mut body = String::new();
        loop {
            match lines.next()? {
                END => break,
                line => body.push_str(line),
            }
        }
        if !is_certificate(&STANDARD.decode(&body).ok()?) {
            return None;
        }
        all.extend([BEGIN, "\n"]);
        // Base64 is ASCII, so no character is cut.
        for line in body.as_bytes().chunks(64) {
            all.extend([std::str::from_utf8(line).ok()?, "\n"]);
        }
        all.extend([END, "\n"]);
    }
    // The lines of a text without line ends are longer here than there.
    (!all.is_empty() && all.len() <= MAX_CERTIFICATES).then_some(all)
}

/// Whether the bytes have a certificate's outer form: one sequence that fills them, which starts with a sequence. A
/// private key starts with a number. Whether the certificate can be trusted is for the test of the connection.
fn is_certificate(der: &[u8]) -> bool {
    let (length, rest) = match der {
        [0x30, 0x81, n, rest @ ..] => (usize::from(*n), rest),
        [0x30, 0x82, a, b, rest @ ..] => (usize::from(u16::from_be_bytes([*a, *b])), rest),
        _ => return false,
    };
    rest.len() == length && rest.first() == Some(&0x30)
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
    /// The secrets that the request names. Whether the caller may read them is not checked yet.
    pub secrets: SecretNames,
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
pub fn new(
    name: &str,
    kind: &str,
    options: Value,
    secret_refs: &Value,
) -> Result<Checked, ApiError> {
    let mut problems = Vec::new();
    let name = named(name, &mut problems);
    let manifest = Manifest::of(kind);
    let (options, secrets) = match manifest {
        Some(manifest) => (
            manifest.merged(&Options::new(), options, &mut problems),
            manifest.secrets(secret_refs, true, &mut problems),
        ),
        None => {
            let kinds: Vec<&str> = MANIFESTS.iter().map(|m| m.kind).collect();
            let text = format!("It must be one of: {}.", kinds.join(", "));
            problems.push(problem("kind", &text));
            (Options::new(), SecretNames::new())
        }
    };
    match (name, manifest) {
        (Some(name), Some(manifest)) if problems.is_empty() => Ok(Checked {
            name: name.name,
            name_key: name.key,
            manifest,
            options,
            secrets,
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
    options: Option<Value>,
    secret_refs: Option<&Value>,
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
    next.secrets = match secret_refs {
        Some(given) => next.manifest.secrets(given, false, &mut problems),
        None => SecretNames::new(),
    };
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

    /// A new connection with a secret in its required slot.
    fn new(name: &str, kind: &str, options: Options) -> Result<Checked, ApiError> {
        super::new(
            name,
            kind,
            Value::Object(options),
            &json!({"password": "main.ops.orders"}),
        )
    }

    fn changed(
        old: Checked,
        name: Option<&str>,
        options: Option<Options>,
    ) -> Result<Checked, ApiError> {
        super::changed(old, name, options.map(Value::Object), None)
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
                "tls": "verify-full", "tls_ca": null, "read.max_sessions": 4, "read.statement_timeout_seconds": 300,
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
            (json!({"tls": "verify-ca", "tls_ca": certificate(1)}), true),
            (json!({"tls_ca": certificate(1)}), true),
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

    /// Bytes of a certificate's outer form, as PEM.
    fn certificate(fill: u8) -> String {
        let mut der = vec![0x30, 0x81, 0x92, 0x30, 0x81, 0x8f];
        der.extend([fill; 0x8f]);
        pem("CERTIFICATE", &der)
    }

    fn pem(label: &str, der: &[u8]) -> String {
        let text = STANDARD.encode(der);
        let lines: Vec<&str> = text
            .as_bytes()
            .chunks(64)
            .filter_map(|line| std::str::from_utf8(line).ok())
            .collect();
        format!(
            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
            lines.join("\n")
        )
    }

    #[test]
    fn the_authorities_are_certificates_and_nothing_else() {
        let (one, two) = (certificate(1), certificate(2));
        let both = format!("{one}{two}");
        assert_eq!(canonical_certificates(&one).as_ref(), Some(&one));
        assert_eq!(canonical_certificates(&both).as_ref(), Some(&both));
        // As another system writes it.
        let other = format!("\r\n{}\r\n{two}", one.replace('\n', "\r\n"));
        assert_eq!(canonical_certificates(&other).as_ref(), Some(&both));

        // The outer form of a private key: a sequence that starts with a number.
        let mut key = vec![0x30, 0x81, 0x92, 0x02, 0x01, 0x00];
        key.extend([7; 0x8f]);
        let broken = |at: usize| one.chars().take(at).collect::<String>();
        for refused in [
            String::new(),
            "\n".to_owned(),
            "marker".to_owned(),
            pem("PRIVATE KEY", &key),
            format!("{one}{}", pem("PRIVATE KEY", &key)),
            format!("{}{one}", pem("RSA PRIVATE KEY", &key)),
            pem("CERTIFICATE", &key),
            pem("CERTIFICATE", &[]),
            format!("{one}marker"),
            format!("marker\n{one}"),
            broken(one.len() - 3),
            broken(40),
            one.replace("MIGS", "M!GS"),
            one.repeat(MAX_CERTIFICATES / one.len() + 1),
        ] {
            assert_eq!(canonical_certificates(&refused), None, "{refused}");
            let found = problems(new("Orders", "postgres", {
                let mut options = orders();
                options.insert("tls_ca".to_owned(), refused.clone().into());
                options
            }));
            let [problem] = found.as_slice() else {
                unreachable!("one problem: {found:?}");
            };
            assert_eq!(problem.field, "options.tls_ca");
            assert!(!problem.problem.contains("marker") && !problem.problem.contains("MIGS"));
        }
    }

    #[test]
    fn an_authority_alone_is_checked_only_against_ones_own() -> Result<(), ApiError> {
        let verify_ca = || options(json!({"tls": "verify-ca"}));
        let fields = |found: Vec<FieldProblem>| -> Vec<String> {
            found.into_iter().map(|p| p.field).collect()
        };
        let old = || new("Orders", "postgres", orders());
        assert_eq!(
            fields(problems(changed(old()?, None, Some(verify_ca())))),
            ["options.tls_ca"]
        );
        let both = options(json!({"tls": "verify-ca", "tls_ca": certificate(1)}));
        let with = || changed(old()?, None, Some(both.clone()));
        assert_eq!(with()?.options["tls_ca"], certificate(1));
        let without = options(json!({"tls_ca": null}));
        assert_eq!(
            fields(problems(changed(with()?, None, Some(without)))),
            ["options.tls_ca"]
        );
        // One that an older release stored keeps its other parts changeable.
        let mut stored = old()?;
        stored.options.extend(verify_ca());
        assert_eq!(changed(stored, Some("Sales"), None)?.name, "Sales");
        Ok(())
    }

    #[test]
    fn a_secret_is_named_by_its_slot() -> Result<(), ApiError> {
        let made = super::new(
            "Orders",
            "postgres",
            Value::Object(orders()),
            &json!({"password": "main.ops.orders", "replication_password": "main.ops.cdc"}),
        )?;
        assert_eq!(
            made.secrets,
            SecretNames::from([
                ("password", Some("main.ops.orders".to_owned())),
                ("replication_password", Some("main.ops.cdc".to_owned())),
            ])
        );
        // What the request does not name is not a change, and only an optional slot can be emptied.
        let next = super::changed(
            made,
            None,
            None,
            Some(&json!({"replication_password": null})),
        )?;
        assert_eq!(
            next.secrets,
            SecretNames::from([("replication_password", None)])
        );
        let next = super::changed(next, Some("Sales"), None, None)?;
        assert!(next.secrets.is_empty());
        let found = problems(super::changed(
            next,
            None,
            None,
            Some(&json!({"password": null})),
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field, "secret_refs.password");
        Ok(())
    }

    #[test]
    fn a_change_refuses_a_slot_that_the_kind_does_not_have() -> Result<(), ApiError> {
        let old = new("Orders", "postgres", orders())?;
        let secret = "hunter2-in-the-wrong-field";
        let found = problems(super::changed(
            old,
            None,
            None,
            Some(&json!({ secret: "main.ops.orders" })),
        ));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].field, "secret_refs");
        assert!(!format!("{found:?}").contains(secret), "{found:?}");
        Ok(())
    }

    #[test]
    fn options_that_are_no_object_are_refused_and_not_quoted() -> Result<(), ApiError> {
        let secret = "postgres://reader:hunter2@db.example.com/orders";
        let refs = json!({"password": "main.ops.orders"});
        for given in [json!(secret), json!([secret]), json!(7), json!(null)] {
            let made = super::new("Orders", "postgres", given.clone(), &refs);
            let old = new("Orders", "postgres", orders())?;
            let next = super::changed(old, None, Some(given.clone()), None);
            for found in [problems(made), problems(next)] {
                let fields: Vec<&str> = found.iter().map(|p| p.field.as_str()).collect();
                assert_eq!(fields, ["options"], "{given}");
                assert!(!format!("{found:?}").contains("hunter2"), "{found:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn a_secret_in_the_wrong_place_is_refused_and_not_quoted() {
        let secret = "hunter2-in-the-wrong-field";
        for (given, field) in [
            (json!(secret), "secret_refs"),
            (json!([secret]), "secret_refs"),
            (json!(null), "secret_refs"),
            (json!({"password": "a.b.c", secret: "a.b.c"}), "secret_refs"),
            (
                json!({"password": {"value": secret}}),
                "secret_refs.password",
            ),
            (json!({"password": null}), "secret_refs.password"),
            (json!({}), "secret_refs.password"),
            (
                json!({"password": "a.b.c", "replication_password": [secret]}),
                "secret_refs.replication_password",
            ),
        ] {
            let found = problems(super::new(
                "Orders",
                "postgres",
                Value::Object(orders()),
                &given,
            ));
            let fields: Vec<&str> = found.iter().map(|p| p.field.as_str()).collect();
            assert_eq!(fields, [field], "{given}");
            assert!(!format!("{found:?}").contains(secret), "{found:?}");
        }
        // It is told together with the other problems of the request.
        let found = problems(super::new("Orders", "postgres", json!({}), &json!({})));
        assert_eq!(found.len(), 4, "{found:?}");
    }

    #[test]
    fn every_kind_is_found_and_names_its_own_fields() {
        let brokers = |list: &str| canonical_servers(list);
        assert_eq!(
            brokers(" B.example.com.:9092,a:9093, b.example.com:9092, [0:0::1]:9092"),
            Some("[::1]:9092,a:9093,b.example.com:9092".to_owned())
        );
        for refused in [
            "", "a", "a:0", "a:65536", "a:9092,", "::1:9092", "[a]:9092", "u@a:9092",
        ] {
            assert_eq!(brokers(refused), None, "{refused}");
        }
        let many: Vec<_> = (0..=MAX_SERVERS).map(|i| format!("b{i}:9092")).collect();
        assert_eq!(brokers(&many.join(",")), None);
        // A broker added to the list is another address: the password would go to it.
        let named = |list| {
            let set = Options::from_iter([("bootstrap_servers".to_owned(), Value::from(list))]);
            KAFKA.address(&set)
        };
        assert_ne!(named("a:9092"), named("a:9092,b:9092"));

        for manifest in manifests() {
            assert_eq!(Manifest::of(manifest.kind), Some(*manifest));
            assert!(manifest.version >= 1);
            for open in manifest.open {
                assert!(manifest.options.iter().any(|f| f.name == *open), "{open}");
            }
        }
        assert!(manifests().is_sorted_by(|a, b| a.kind < b.kind));
        assert_eq!(Manifest::of("mysql"), None);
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
                "tls_ca": certificate(1),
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

    /// An Iceberg REST catalog at `uri`, with `more` laid over its options.
    fn lake(uri: &str, more: &Value) -> Result<Checked, ApiError> {
        let mut options = json!({"uri": uri});
        if let (Some(options), Some(more)) = (options.as_object_mut(), more.as_object()) {
            options.extend(more.clone());
        }
        super::new(
            "Lake",
            "iceberg_rest",
            options,
            &json!({"credential": "main.ops.lake"}),
        )
    }

    const LAKE: &str = "https://lake.example.com/api/catalog";

    #[test]
    fn an_address_has_one_spelling_and_carries_nothing_else() {
        for (written, stored) in [
            (
                "https://Lake.Example.com./API/",
                "https://lake.example.com/API",
            ),
            ("https://lake.example.com:443", "https://lake.example.com"),
            (
                "https://lake.example.com:8443//",
                "https://lake.example.com:8443",
            ),
            ("https://10.0.0.7/a/b", "https://10.0.0.7/a/b"),
            ("https://[2001:DB8::1]:8181/", "https://[2001:db8::1]:8181"),
        ] {
            assert_eq!(canonical_url(written).as_deref(), Some(stored), "{written}");
            assert_eq!(canonical_url(stored).as_deref(), Some(stored), "{stored}");
        }
        for refused in [
            "",
            "lake.example.com",
            "http://lake.example.com",
            "ftp://lake.example.com",
            "https://",
            "https://lake.example.com:0",
            "https://lake.example.com:99999",
            "https://reader@lake.example.com",
            "https://reader:pw@lake.example.com",
            "https://@lake.example.com",
            "https://lake.example.com\\@evil.example.com",
            "https://lake.example.com/?token=pw",
            "https://lake.example.com/#pw",
            " https://lake.example.com",
            "https://lake.exam\nple.com",
            "https://lake.example.com/a b",
            "https://-lake.example.com",
        ] {
            assert_eq!(canonical_url(refused), None, "{refused}");
        }
        let long = format!("{LAKE}/{}", "a".repeat(MAX_URL));
        assert_eq!(canonical_url(&long), None);
    }

    #[test]
    fn a_catalog_is_signed_in_to_with_a_token_or_as_a_client() -> Result<(), ApiError> {
        let fields = |found: Vec<FieldProblem>| -> Vec<String> {
            found.into_iter().map(|p| p.field).collect()
        };
        let client = json!({
            "auth": "oauth2_client_credentials", "client_id": "reader", "scope": "PRINCIPAL_ROLE:ALL",
            "token_uri": "https://login.example.com/token",
        });
        for good in [json!({}), json!({"warehouse": "w"}), client.clone()] {
            assert!(lake(LAKE, &good).is_ok(), "{good}");
        }
        for (bad, field) in [
            (
                json!({"auth": "oauth2_client_credentials"}),
                "options.client_id",
            ),
            (json!({"client_id": "reader"}), "options.client_id"),
            (json!({"scope": "all"}), "options.scope"),
            (
                json!({"token_uri": "https://login.example.com"}),
                "options.token_uri",
            ),
            (json!({"auth": "sigv4"}), "options.auth"),
            (json!({"uri": "http://lake.example.com"}), "options.uri"),
            (json!({"database": "shop"}), "options"),
        ] {
            assert_eq!(fields(problems(lake(LAKE, &bad))), [field], "{bad}");
        }
        // Back to a token, its client's options have to go with it.
        let old = lake(LAKE, &client)?;
        let bearer = || options(json!({"auth": "bearer"}));
        let found = fields(problems(changed(old, None, Some(bearer()))));
        assert_eq!(
            found,
            ["options.client_id", "options.scope", "options.token_uri"]
        );
        let all = options(json!({
            "auth": null, "client_id": null, "scope": null, "token_uri": null,
        }));
        let next = changed(lake(LAKE, &client)?, None, Some(all))?;
        assert_eq!(Value::Object(next.options), json!({"uri": LAKE}));
        Ok(())
    }

    #[test]
    fn a_catalogs_secret_moves_with_every_address_it_goes_to() -> Result<(), ApiError> {
        let client = json!({"auth": "oauth2_client_credentials", "client_id": "reader"});
        for (from, change, moves) in [
            (
                json!({}),
                json!({"uri": format!("{LAKE}/"), "auth": "bearer"}),
                false,
            ),
            (json!({}), json!({"warehouse": "other"}), false),
            (
                client.clone(),
                json!({"client_id": "b", "scope": "s"}),
                false,
            ),
            (json!({}), json!({"uri": "https://evil.example.com"}), true),
            (json!({}), client.clone(), true),
            (
                client,
                json!({"token_uri": "https://evil.example.com"}),
                true,
            ),
            (json!({}), json!({"tls_ca": certificate(1)}), true),
        ] {
            let text = change.to_string();
            let old = lake(LAKE, &from)?.options;
            let next = changed(lake(LAKE, &from)?, None, Some(options(change)))?;
            assert_eq!(
                ICEBERG_REST.moves_secret(&old, &next.options),
                moves,
                "{text}"
            );
        }
        // Two warehouses behind one address are two catalogs.
        let at = |more: Value| -> Result<String, ApiError> {
            Ok(ICEBERG_REST.address(&lake(LAKE, &more)?.options))
        };
        assert_eq!(at(json!({"warehouse": "w"}))?, format!("address:{LAKE} w"));
        assert_ne!(at(json!({"warehouse": "w"}))?, at(json!({}))?);
        // Whoever may only see the connection is told which catalog it is, and not how it is signed in to.
        let made = lake(LAKE, &json!({"warehouse": "w"}))?;
        assert_eq!(
            Value::Object(made.manifest.answered(&made.options, false)),
            json!({"uri": LAKE, "warehouse": "w"})
        );
        Ok(())
    }
}
