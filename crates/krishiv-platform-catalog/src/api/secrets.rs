// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The shapes of the secrets' routes (catalog section 5.5 and the section 11 row; CR1-S part 2): the bodies of
//! `GET/POST /secrets`, `POST /secrets/{id}:rotate` and `PATCH /secrets/{id}`, the rules of a secret's binding
//! (its kind and host), and the four route entries. The handlers are in [`super::browse::secrets`].
//!
//! **Never readable.** No body here carries a value out: [`SecretItem`] has none, and the request bodies hold it as a
//! [`Secret`], whose `Debug` prints `<redacted>`.
//! `POST /secrets` and `:rotate` are [`RouteEntry::secret_request`]s: the frame never keys them, so no fast hash of a
//! body with a value sits in `idempotency_keys` (a retry after a lost answer is a `409` or a second rotate).
//!
//! **The binding is written only with the value** (section 5.5): the kind and the host are set at the creation and
//! at a `:rotate` with a new value, never by a `PATCH` (`400 KRISHIV_SECRET_BINDING_FIXED`), so `MANAGE`
//! ("administer, never see") cannot point a value it never saw at another host. A `git_credential` has a host and a
//! `generic` secret none; either missing or extra is `400 invalid_request`.
//!
//! A secret is deleted with `DELETE /objects/{id}` (hard, never in the trash, catalog section 10) and read with
//! `GET /objects/{id}`; the sandbox's `GET /internal/compute/v1/secrets/{name}:value` waits for the owner (NB-R9)
//! and is not here.

use std::fmt;
use std::marker::PhantomData;
use std::net::Ipv6Addr;

use krishiv_platform_api::openapi::{Answer, Doc, page_of, schema};
use krishiv_platform_api::{Audit, Credential, Method, QueryParam, RouteEntry, VersionField};
use krishiv_platform_types::Secret;
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use utoipa::ToSchema;

/// The class of a `PATCH` (or `ALTER SECRET`) that names the kind or the host.
pub const SECRET_BINDING_FIXED: &str = "KRISHIV_SECRET_BINDING_FIXED";

/// The class of a value longer than [`VALUE_MAX_BYTES`] (`413`).
pub const SECRET_TOO_LARGE: &str = "KRISHIV_SECRET_TOO_LARGE";

/// The longest value, in bytes, a secret takes (a key file or a certificate chain fits).
pub const VALUE_MAX_BYTES: usize = 64 * 1024;

/// What a secret is for: the store's `secrets.secret_kind`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecretKind {
    /// Any value a job, a connection or the gateway uses. SQL makes only these.
    #[default]
    Generic,
    /// A Git credential, sent only to its `host` (notebooks section 9).
    GitCredential,
}

impl SecretKind {
    /// The kind as the wire and the store write it.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Generic => "generic",
            Self::GitCredential => "git_credential",
        }
    }
}

/// A secret's binding: its kind and, for a `git_credential`, its host. Each version of the value carries its own,
/// and the resolve reads it with the value (finding 12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    /// The kind.
    pub kind: SecretKind,
    /// The host of a `git_credential` in the one form that is stored ([`git_host`]). `None` for a `generic` secret.
    pub host: Option<String>,
}

/// Why a body's binding is refused: `400`, but [`BindingProblem::ValueTooLarge`] `413`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingProblem {
    /// A `git_credential` without a host, or with an empty one (`invalid_request`).
    HostMissing,
    /// A host that is none, or that is written with more than a host and a port (`invalid_request`).
    HostInvalid,
    /// A host on a `generic` secret (`invalid_request`).
    HostNotAllowed,
    /// The value is empty (`invalid_request`).
    ValueEmpty,
    /// The value is longer than [`VALUE_MAX_BYTES`] ([`SECRET_TOO_LARGE`], `413`).
    ValueTooLarge,
    /// A `PATCH` names the kind or the host ([`SECRET_BINDING_FIXED`]).
    Fixed,
}

impl BindingProblem {
    /// The error code the answer carries.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::HostMissing | Self::HostInvalid | Self::HostNotAllowed | Self::ValueEmpty => {
                "invalid_request"
            }
            Self::ValueTooLarge => SECRET_TOO_LARGE,
            Self::Fixed => SECRET_BINDING_FIXED,
        }
    }

    /// The answer's status.
    #[must_use]
    pub const fn status(self) -> u16 {
        match self {
            Self::ValueTooLarge => 413,
            Self::HostMissing
            | Self::HostInvalid
            | Self::HostNotAllowed
            | Self::ValueEmpty
            | Self::Fixed => 400,
        }
    }
}

fn bound(kind: SecretKind, host: Option<&str>) -> Result<Binding, BindingProblem> {
    match (kind, host) {
        (SecretKind::GitCredential, None) => Err(BindingProblem::HostMissing),
        (SecretKind::GitCredential, Some(host)) if host.trim().is_empty() => {
            Err(BindingProblem::HostMissing)
        }
        (SecretKind::Generic, Some(_)) => Err(BindingProblem::HostNotAllowed),
        (SecretKind::GitCredential, Some(host)) => Ok(Binding {
            kind,
            host: Some(git_host(host).ok_or(BindingProblem::HostInvalid)?),
        }),
        (SecretKind::Generic, None) => Ok(Binding { kind, host: None }),
    }
}

/// A Git host in the one form that is stored, which is how a repository's address writes it: lower case, an
/// international name in its `xn--` form, no dot at the end, an IPv6 address in brackets, and the port only when it is
/// not 443. `None` when `text` is no such host: it has a scheme, a user or a path, or a letter outside ASCII, which is
/// refused and not turned into a name the sender did not see.
#[must_use]
pub fn git_host(text: &str) -> Option<String> {
    let (host, port) = match text.strip_prefix('[') {
        Some(rest) => {
            let (address, after) = rest.split_once(']')?;
            let address: Ipv6Addr = address.parse().ok()?;
            let port = match after {
                "" => None,
                after => Some(after.strip_prefix(':')?),
            };
            (format!("[{address}]"), port)
        }
        None => {
            let (host, port) = match text.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (text, None),
            };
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
            if name.len() > 253 || !name.split('.').all(label) {
                return None;
            }
            (name.to_ascii_lowercase(), port)
        }
    };
    let port = match port {
        // `parse` alone would take a sign.
        Some(port) if port.bytes().all(|b| b.is_ascii_digit()) => {
            port.parse::<u16>().ok().filter(|port| *port > 0)?
        }
        Some(_) => return None,
        None => 443,
    };
    Some(if port == 443 {
        host
    } else {
        format!("{host}:{port}")
    })
}

fn value_fits(value: &Secret) -> Result<(), BindingProblem> {
    let len = value.expose().len();
    if len == 0 {
        Err(BindingProblem::ValueEmpty)
    } else if len > VALUE_MAX_BYTES {
        Err(BindingProblem::ValueTooLarge)
    } else {
        Ok(())
    }
}

/// `GET /secrets` item and the answer of the writes: a secret's facts, **never its value**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SecretItem {
    /// The secret's id, an object's.
    pub id: String,
    /// The schema's id.
    pub schema_id: String,
    /// Its name as created.
    pub name: String,
    /// The dotted name, `catalog.schema.name`, quoted as the wire module says.
    pub full_name: String,
    /// The kind.
    pub kind: SecretKind,
    /// A `git_credential`'s host, else `null`.
    pub host: Option<String>,
    /// Its owner's principal id.
    pub owner: String,
    /// The comment, if any.
    pub comment: Option<String>,
    /// The version of the value the resolve reads; older ones are deleted at the rotate.
    pub current_version: i64,
    /// When the value was last replaced; `null` before the first `:rotate`.
    pub rotated_at: Option<String>,
    /// When it was created.
    pub created_at: String,
    /// When it last changed.
    pub updated_at: String,
    /// The row's version (`ETag`, TA4.5).
    pub version: i64,
}

/// A `T` read from a JSON object only. A derived struct also reads an array, its fields in their order, so a bare
/// `["…"]` would be a new value. The error of any other body names nothing of it, as serde's own does: it may be the
/// value itself.
#[derive(Debug, Clone)]
pub struct Fields<T>(pub T);

struct FieldsVisitor<T>(PhantomData<T>);

/// The refusal of a body that is no object, whatever it holds.
fn no_fields<T, E: serde::de::Error>() -> Result<T, E> {
    Err(E::custom("it is not a set of named fields"))
}

impl<'de, T: Deserialize<'de>> Visitor<'de> for FieldsVisitor<T> {
    type Value = Fields<T>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a set of named fields")
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        T::deserialize(MapAccessDeserializer::new(map)).map(Fields)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, _: A) -> Result<Self::Value, A::Error> {
        no_fields()
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        no_fields()
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        no_fields()
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        no_fields()
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        no_fields()
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        no_fields()
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        no_fields()
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Fields<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(FieldsVisitor(PhantomData))
    }
}

/// `POST /secrets` body: a new secret and its first value. The console and the CLI send it; SQL from a console
/// cell is refused, as the value would sit in the query history.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretCreate {
    /// The schema it goes in.
    pub schema_id: String,
    /// Its name, one bare part.
    pub name: String,
    /// The kind; `generic` when left out.
    #[serde(default)]
    pub kind: SecretKind,
    /// A `git_credential`'s host (`example.com`, `example.com:8088`); required for that kind, refused for the other.
    /// No scheme, user or path; an international name in its `xn--` form. It is kept in lower case, without port 443.
    #[serde(default)]
    pub host: Option<String>,
    /// The value. Never in an answer, a log line or an audit record.
    #[serde(deserialize_with = "unnamed")]
    pub value: Secret,
    /// A comment.
    #[serde(default)]
    pub comment: Option<String>,
}

impl SecretCreate {
    /// The binding the first version gets.
    ///
    /// # Errors
    /// [`BindingProblem`]: the host missing or extra for the kind, or the value's length.
    pub fn binding(&self) -> Result<Binding, BindingProblem> {
        value_fits(&self.value)?;
        bound(self.kind, self.host.as_deref())
    }
}

/// `POST /secrets/{id}:rotate` body: a new value, and with it, only here, a new kind or host.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretRotate {
    /// The new value.
    #[serde(deserialize_with = "unnamed")]
    pub value: Secret,
    /// A new kind; left out, the current one.
    #[serde(default)]
    pub kind: Option<SecretKind>,
    /// A new host, written as at the creation; left out, the current one when the kind stays `git_credential`.
    #[serde(default)]
    pub host: Option<String>,
}

impl SecretRotate {
    /// The binding the new version gets, from the current one. A change to `generic` drops the host; a change to
    /// `git_credential` needs one.
    ///
    /// # Errors
    /// [`BindingProblem`]: the host missing or extra for the new kind, or the value's length.
    pub fn binding(&self, current: &Binding) -> Result<Binding, BindingProblem> {
        value_fits(&self.value)?;
        let kind = self.kind.unwrap_or(current.kind);
        let host = match (&self.host, kind == current.kind) {
            (Some(host), _) => Some(host.as_str()),
            (None, true) => current.host.as_deref(),
            (None, false) => None,
        };
        bound(kind, host)
    }
}

/// `PATCH /secrets/{id}` body: a JSON merge patch of the comment only; takes `If-Match`. The kind and the host are
/// never changed here: read the body with [`SecretPatch::read`], which refuses them with
/// [`SECRET_BINDING_FIXED`] before any other field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SecretPatch {
    /// The new comment; `null` removes it; left out, it stays.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<String>, nullable = true)]
    pub comment: Option<Option<String>>,
}

impl SecretPatch {
    /// The fields a patch may never name.
    pub const FIXED: [&'static str; 2] = ["kind", "host"];

    /// Reads a patch body. `Ok(None)` is a body that is not a patch (not an object, an unknown field, a wrong type):
    /// the handler answers it as it answers any malformed body.
    ///
    /// # Errors
    /// [`BindingProblem::Fixed`] when the body names `kind` or `host`, whatever else it holds.
    pub fn read(body: &serde_json::Value) -> Result<Option<Self>, BindingProblem> {
        // A list would be read as the fields in their order.
        let Some(fields) = body.as_object() else {
            return Ok(None);
        };
        if Self::FIXED.iter().any(|f| fields.contains_key(*f)) {
            return Err(BindingProblem::Fixed);
        }
        Ok(serde_json::from_value(body.clone()).ok())
    }
}

/// Reads a value with an error that does not repeat it, as serde's own does with a number.
fn unnamed<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Secret, D::Error> {
    Secret::deserialize(deserializer).map_err(|_| D::Error::custom("`value` is not a text"))
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Any member of the workspace; the handler decides on the secret (catalog-model section 4: `READ` to use,
/// `MANAGE` to administer, `CREATE SECRET` on the schema).
const WS_USE: Credential = Credential::Needs {
    verb: "use",
    resource_kind: "workspace",
};

const NOT_VISIBLE: Answer = Answer::empty(404, "No such secret, or the caller cannot see it.");
const BINDING_400: Answer = Answer::empty(
    400,
    "`invalid_request`: a `git_credential` without a host or with one that is not a host and a port, a host on a \
     `generic` secret, or an empty value.",
);
const NO_KEY_503: Answer = Answer::empty(
    503,
    "`KRISHIV_SECRET_KEY_UNAVAILABLE`: the install has no root key, or it does not answer. \
     `KRISHIV_SECRET_KEY_REFUSED`: the organization's root key refused. Nothing was changed.",
);

const TOO_LARGE_413: Answer =
    Answer::empty(413, "`KRISHIV_SECRET_TOO_LARGE`: the value is past 64 KiB.");

const SECRETS_QUERY: &[QueryParam] = &[
    QueryParam::optional(
        "schema",
        "Only the secrets of this schema id; one the caller cannot see has none.",
    ),
    QueryParam::one_of(
        "kind",
        "Only secrets of this kind.",
        &["generic", "git_credential"],
    ),
];

/// `GET /api/v1/w/{ws}/secrets`.
pub static SECRETS: RouteEntry = RouteEntry::new(
    Method::Get,
    "/api/v1/w/{ws}/secrets",
    WS_USE,
    Audit::ReadNotRecorded,
)
.phase(2)
.lists(&["the names of its catalog, schema and itself, by their bytes", "id"])
.query(SECRETS_QUERY)
.doc(Doc {
    operation_id: "list_secrets",
    summary: "The secrets the caller may see, by the names of their catalog, schema and themselves; no value in any \
              item.",
    request: None,
    answers: &[Answer::json(
        200,
        "A page of secrets.",
        page_of::<SecretItem>,
    )],
});

/// `POST /api/v1/w/{ws}/secrets`.
pub static SECRET_CREATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/secrets",
    WS_USE,
    Audit::Action("secret.create"),
)
.phase(2)
.records_own_denials()
.secret_request()
.doc(Doc {
    operation_id: "create_secret",
    summary: "Creates a secret with its first value, kind and host. Needs `CREATE SECRET` and `USE` on the schema. \
              `Idempotency-Key` is ignored, so that nothing of the value is kept: a repeat is `409`.",
    request: Some(schema::<SecretCreate>),
    answers: &[
        Answer::json(201, "The secret, without its value.", schema::<SecretItem>),
        BINDING_400,
        TOO_LARGE_413,
        Answer::empty(
            403,
            "`permission_denied`: no `CREATE SECRET` or no `USE` on the schema. `quota_exceeded`: objects per schema.",
        ),
        Answer::empty(404, "No such schema, or the caller cannot see it."),
        Answer::empty(409, "`conflict`: a live secret of the schema has the name."),
        NO_KEY_503,
    ],
});

/// `POST /api/v1/w/{ws}/secrets/{id}:rotate`.
pub static SECRET_ROTATE: RouteEntry = RouteEntry::new(
    Method::Post,
    "/api/v1/w/{ws}/secrets/{id}:rotate",
    WS_USE,
    Audit::Action("secret.rotate"),
)
.phase(2)
.records_own_denials()
.secret_request()
.doc(Doc {
    operation_id: "rotate_secret",
    summary: "Replaces the value, and with it only, the kind or host; the older versions are deleted. Needs \
              `MANAGE` on the secret or ownership. Takes no `If-Match`: a rotate replaces whatever value is current. \
              `Idempotency-Key` is ignored, so that nothing of the value is kept.",
    request: Some(schema::<SecretRotate>),
    answers: &[
        Answer::json(
            200,
            "The secret after the rotate, without its value.",
            schema::<SecretItem>,
        ),
        BINDING_400,
        TOO_LARGE_413,
        Answer::empty(
            403,
            "The caller sees the secret but has neither `MANAGE` on it nor owns it.",
        ),
        NOT_VISIBLE,
        NO_KEY_503,
    ],
});

/// `PATCH /api/v1/w/{ws}/secrets/{id}`.
pub static SECRET_PATCH: RouteEntry = RouteEntry::new(
    Method::Patch,
    "/api/v1/w/{ws}/secrets/{id}",
    WS_USE,
    Audit::Action("secret.update"),
)
.phase(2)
.records_own_denials()
.versioned(VersionField::Version)
.doc(Doc {
    operation_id: "patch_secret",
    summary: "Changes a secret's comment; `If-Match` on its version. Never the kind or host. Needs `MANAGE` on it \
              or ownership.",
    request: Some(schema::<SecretPatch>),
    answers: &[
        Answer::json(
            200,
            "The secret after the change, without its value.",
            schema::<SecretItem>,
        ),
        Answer::empty(
            400,
            "`KRISHIV_SECRET_BINDING_FIXED`: the body names `kind` or `host` (change them with `:rotate` and a new \
             value). `invalid_request`: the comment is longer than 4,000 characters or holds U+0000.",
        ),
        Answer::empty(
            403,
            "The caller sees the secret but has neither `MANAGE` on it nor owns it.",
        ),
        NOT_VISIBLE,
        Answer::empty(412, "The secret changed since the version in `If-Match`."),
    ],
});

/// The secrets' entries, mounted by [`super::browse::mount_browse`].
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&SECRETS, &SECRET_CREATE, &SECRET_ROTATE, &SECRET_PATCH]
}

#[cfg(test)]
mod tests {
    use krishiv_platform_api::openapi::{Surface, document};
    use krishiv_platform_api::{RouteTable, frame_entries};
    use krishiv_platform_types::Secret;
    use serde_json::json;

    use super::{
        Binding, BindingProblem, SECRET_BINDING_FIXED, SECRET_TOO_LARGE, SecretCreate, SecretItem,
        SecretKind, SecretPatch, SecretRotate, VALUE_MAX_BYTES, entries, git_host,
    };

    fn create(body: serde_json::Value) -> Result<SecretCreate, serde_json::Error> {
        serde_json::from_value(body)
    }

    fn rotate(body: serde_json::Value) -> Result<SecretRotate, serde_json::Error> {
        serde_json::from_value(body)
    }

    fn git(host: &str) -> Binding {
        Binding {
            kind: SecretKind::GitCredential,
            host: Some(host.into()),
        }
    }

    const GENERIC: Binding = Binding {
        kind: SecretKind::Generic,
        host: None,
    };

    #[test]
    fn a_creation_binds_the_kind_and_host_with_the_value() -> Result<(), serde_json::Error> {
        let plain = create(json!({"schema_id": "s", "name": "pw", "value": "x"}))?;
        assert_eq!(plain.binding(), Ok(GENERIC));
        let bound = create(json!({
            "schema_id": "s", "name": "gh", "kind": "git_credential", "host": "example.com:8088", "value": "t"
        }))?;
        assert_eq!(bound.binding(), Ok(git("example.com:8088")));
        let hostless = create(
            json!({"schema_id": "s", "name": "gh", "kind": "git_credential", "value": "t"}),
        )?;
        assert_eq!(hostless.binding(), Err(BindingProblem::HostMissing));
        let extra = create(json!({"schema_id": "s", "name": "pw", "host": "h", "value": "x"}))?;
        assert_eq!(extra.binding(), Err(BindingProblem::HostNotAllowed));
        assert_eq!(BindingProblem::HostMissing.code(), "invalid_request");
        assert!(
            create(json!({"schema_id": "s", "name": "pw", "value": "x", "owner": "o"})).is_err()
        );
        assert!(create(json!({"schema_id": "s", "name": "pw"})).is_err());
        Ok(())
    }

    #[test]
    fn a_value_is_neither_empty_nor_past_the_limit() {
        let sized = |len: usize| SecretCreate {
            schema_id: "s".into(),
            name: "n".into(),
            kind: SecretKind::Generic,
            host: None,
            value: Secret::new("v".repeat(len)),
            comment: None,
        };
        assert_eq!(sized(0).binding(), Err(BindingProblem::ValueEmpty));
        assert_eq!(sized(VALUE_MAX_BYTES).binding(), Ok(GENERIC));
        assert_eq!(
            sized(VALUE_MAX_BYTES + 1).binding(),
            Err(BindingProblem::ValueTooLarge)
        );
        assert_eq!(
            (
                BindingProblem::ValueTooLarge.status(),
                BindingProblem::ValueTooLarge.code()
            ),
            (413, SECRET_TOO_LARGE)
        );
        assert_eq!(BindingProblem::ValueEmpty.status(), 400);
        let empty = SecretRotate {
            value: Secret::new(""),
            kind: None,
            host: None,
        };
        assert_eq!(empty.binding(&GENERIC), Err(BindingProblem::ValueEmpty));
    }

    #[test]
    fn a_rotate_keeps_or_changes_the_binding_only_with_a_value() -> Result<(), serde_json::Error> {
        let current = git("example.com");
        assert_eq!(
            rotate(json!({"value": "n"}))?.binding(&current),
            Ok(current.clone())
        );
        assert_eq!(
            rotate(json!({"value": "n", "host": "git.example.org"}))?.binding(&current),
            Ok(git("git.example.org"))
        );
        assert_eq!(
            rotate(json!({"value": "n", "kind": "generic"}))?.binding(&current),
            Ok(GENERIC)
        );
        assert_eq!(
            rotate(json!({"value": "n", "kind": "generic", "host": "h"}))?.binding(&current),
            Err(BindingProblem::HostNotAllowed)
        );
        assert_eq!(
            rotate(json!({"value": "n", "kind": "git_credential"}))?.binding(&GENERIC),
            Err(BindingProblem::HostMissing)
        );
        assert_eq!(
            rotate(json!({"value": "n", "kind": "git_credential", "host": "h"}))?.binding(&GENERIC),
            Ok(git("h"))
        );
        assert_eq!(
            rotate(json!({"value": "n", "kind": "git_credential", "host": ""}))?.binding(&GENERIC),
            Err(BindingProblem::HostMissing)
        );
        assert_eq!(
            rotate(json!({"value": "n", "host": "h"}))?.binding(&GENERIC),
            Err(BindingProblem::HostNotAllowed)
        );
        assert!(rotate(json!({"kind": "generic"})).is_err());
        Ok(())
    }

    #[test]
    fn a_patch_never_names_the_binding() {
        for body in [
            json!({"kind": "generic"}),
            json!({"host": "h"}),
            json!({"comment": "c", "host": null}),
            json!({"kind": "git_credential", "owner": "o"}),
        ] {
            assert_eq!(SecretPatch::read(&body), Err(BindingProblem::Fixed));
        }
        assert_eq!(BindingProblem::Fixed.code(), SECRET_BINDING_FIXED);
        assert_eq!(
            SecretPatch::read(&json!({})),
            Ok(Some(SecretPatch { comment: None }))
        );
        assert_eq!(
            SecretPatch::read(&json!({"comment": null})),
            Ok(Some(SecretPatch {
                comment: Some(None)
            }))
        );
        assert_eq!(SecretPatch::read(&json!({"owner": "o"})), Ok(None));
        assert_eq!(SecretPatch::read(&json!([1])), Ok(None));
    }

    #[test]
    fn no_body_shows_a_value() -> Result<(), serde_json::Error> {
        let body = create(json!({"schema_id": "s", "name": "pw", "value": "hunter2"}))?;
        assert!(!format!("{body:?}").contains("hunter2"));
        let body = rotate(json!({"value": "hunter2"}))?;
        assert!(!format!("{body:?}").contains("hunter2"));
        let item: SecretItem = serde_json::from_value(json!({
            "id": "i", "schema_id": "s", "name": "pw", "full_name": "c.s.pw", "kind": "generic", "host": null,
            "owner": "o", "comment": null, "current_version": 1, "rotated_at": null,
            "created_at": "2026-12-18T00:00:00Z", "updated_at": "2026-12-18T00:00:00Z", "version": 1
        }))?;
        let fields = serde_json::to_value(&item)?;
        assert!(fields.get("value").is_none());
        assert_eq!(SecretKind::GitCredential.word(), "git_credential");
        assert_eq!(
            serde_json::to_value(SecretKind::Generic)?,
            SecretKind::Generic.word()
        );
        Ok(())
    }

    /// The entries make a table with the frame, and the document a later release publishes from them is written
    /// without a problem.
    #[test]
    fn the_entries_document_with_the_frame() -> Result<(), String> {
        let mut all = frame_entries();
        all.extend(entries());
        let table = RouteTable::new(all).map_err(|p| format!("{p:?}"))?;
        let doc = document(&table, Surface::Public).map_err(|p| format!("{p:?}"))?;
        let paths = doc
            .get("paths")
            .and_then(|p| p.as_object())
            .ok_or("no paths")?;
        assert!(paths.contains_key("/api/v1/w/{ws}/secrets"));
        assert!(paths.contains_key("/api/v1/w/{ws}/secrets/{id}:rotate"));
        let schemas = &doc["components"]["schemas"];
        assert!(schemas["SecretItem"]["properties"].get("value").is_none());
        assert_eq!(
            schemas["SecretCreate"]["properties"]["value"]["$ref"],
            "#/components/schemas/Secret"
        );
        assert_eq!(schemas["Secret"]["format"], "password");
        Ok(())
    }

    #[test]
    fn a_host_is_kept_in_one_form() {
        for (sent, kept) in [
            ("example.com", "example.com"),
            ("Example.COM", "example.com"),
            ("example.com.", "example.com"),
            ("example.com:443", "example.com"),
            ("example.com:0443", "example.com"),
            ("example.com:8443", "example.com:8443"),
            ("xn--bcher-kva.example", "xn--bcher-kva.example"),
            ("git_server:80", "git_server:80"),
            ("10.0.0.7:3000", "10.0.0.7:3000"),
            ("[2001:DB8:0::1]", "[2001:db8::1]"),
            ("[::1]:8443", "[::1]:8443"),
            ("[::1]:443", "[::1]"),
        ] {
            assert_eq!(git_host(sent).as_deref(), Some(kept), "{sent}");
            assert_eq!(git_host(kept).as_deref(), Some(kept), "{kept} again");
        }
    }

    #[test]
    fn what_is_more_or_less_than_a_host_is_refused() {
        let long = format!("{}.example", "a".repeat(64));
        let longer = ["a".repeat(60).as_str(); 5].join(".");
        for sent in [
            "https://example.com",
            "me@example.com",
            "example.com/repo",
            "example.com?x",
            "example.com ",
            " example.com",
            "example.com\n",
            "bücher.example",
            "example..com",
            ".example.com",
            "example.com..",
            ".",
            "-a.example",
            "a-.example",
            "example.com:",
            "example.com:0",
            "example.com:+80",
            "example.com:65536",
            "example.com:80:80",
            ":443",
            "::1",
            "[::1",
            "[::1]443",
            "[::1]:",
            "[fe80::1%eth0]",
            "[example.com]",
            long.as_str(),
            longer.as_str(),
        ] {
            assert_eq!(git_host(sent), None, "{sent:?}");
        }
    }

    #[test]
    fn a_value_of_a_wrong_type_is_not_repeated() {
        let sent = r#"{"value": 90210777}"#;
        let refused = serde_json::from_str::<SecretRotate>(sent)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(refused.contains("`value` is not a text"), "{refused}");
        assert!(!refused.contains("90210777"), "{refused}");
    }
}
