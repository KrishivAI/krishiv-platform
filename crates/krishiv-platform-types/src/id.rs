// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Resource ids: a UUID (version 7 when `platformd` makes it) written outside Postgres as `<prefix>_<26
//! characters>`, Crockford base 32 in lower case of the 128 bits. One Rust type per resource, so a job id cannot be
//! passed where a run id is expected, and one list of prefixes ([`ID_KINDS`]) that a test keeps free of duplicates.
//! Parsing refuses a wrong prefix; the API answers it with `400 invalid_request`.
//!
//! Ids are never secrets (a version 7 id shows when it was made). Making a new id is the caller's job
//! (`Uuid::now_v7()` in `platformd`, a fixed UUID in a test): this crate does no I/O and reads no clock.

use std::fmt;
use std::str::FromStr;

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

/// The 32 characters of the id body, Crockford base 32 in lower case (no `i`, `l`, `o`, `u`).
pub const ID_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Length of the id body after `<prefix>_`: 26 characters of 5 bits hold the 128 bits (the first carries 3).
pub const ID_BODY_LEN: usize = 26;

/// One resource kind and its id prefix: a row of the prefix list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdKind {
    /// The resource kind as the API and the error messages name it (`workspace`).
    pub name: &'static str,
    /// The prefix written before `_` (`ws`).
    pub prefix: &'static str,
}

impl IdKind {
    /// The kind of [`ID_KINDS`] named `name` (`workspace`), if any: how a stored `(type, uuid)` pair is shown.
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        ID_KINDS.iter().copied().find(|k| k.name == name)
    }

    /// The id of this kind for `uuid`, as the API writes it (`ws_...`).
    #[must_use]
    pub fn format(self, uuid: Uuid) -> String {
        let mut body = [0u8; ID_BODY_LEN];
        encode_body(uuid, &mut body);
        let mut text = String::with_capacity(self.prefix.len() + 1 + ID_BODY_LEN);
        text.push_str(self.prefix);
        text.push('_');
        text.extend(body.iter().map(|&b| char::from(b)));
        text
    }
}

/// Why a string is not an id of the expected kind.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// The string has no `_`, or its prefix is another kind's (or none on the list).
    #[error("expected a {kind} id (prefix `{expected}_`)")]
    WrongPrefix {
        /// The kind that was expected.
        kind: &'static str,
        /// Its prefix.
        expected: &'static str,
    },
    /// The prefix is right but the body is not 26 characters of the id alphabet, or does not fit 128 bits.
    #[error("this is not a {kind} id")]
    Malformed {
        /// The kind that was expected.
        kind: &'static str,
    },
}

/// A typed resource id. Implemented by every id type of [`ID_KINDS`]; generic code (the API's path extractors)
/// uses it to parse and print any of them.
pub trait PlatformId: Copy + Eq + std::hash::Hash + fmt::Display + FromStr<Err = IdError> {
    /// The kind and prefix of this id type.
    const KIND: IdKind;

    /// Wraps a UUID (as stored in Postgres) in this id type.
    fn from_uuid(uuid: Uuid) -> Self;

    /// The UUID behind the id, as stored in Postgres.
    fn as_uuid(&self) -> Uuid;
}

/// Writes the 26-character body of a UUID.
fn encode_body(uuid: Uuid, out: &mut [u8; ID_BODY_LEN]) {
    let value = uuid.as_u128();
    for (i, slot) in out.iter_mut().enumerate() {
        let shift = 5 * (ID_BODY_LEN - 1 - i);
        let index = usize::try_from((value >> shift) & 0x1f).unwrap_or(0);
        *slot = ID_ALPHABET[index];
    }
}

/// The 5-bit value of one body character, or `None` outside the alphabet (upper case included).
fn decode_char(c: u8) -> Option<u128> {
    // `zip` rather than `Iterator::position`: the store's call-site test watches the method call text.
    ID_ALPHABET
        .iter()
        .zip(0u128..)
        .find_map(|(&a, value)| (a == c).then_some(value))
}

/// Reads a 26-character body; `None` when malformed or when the first character carries more than 3 bits.
fn decode_body(body: &str) -> Option<Uuid> {
    let bytes = body.as_bytes();
    if bytes.len() != ID_BODY_LEN {
        return None;
    }
    let mut value: u128 = 0;
    for (i, &c) in bytes.iter().enumerate() {
        let digit = decode_char(c)?;
        if i == 0 && digit > 7 {
            return None;
        }
        value = (value << 5) | digit;
    }
    Some(Uuid::from_u128(value))
}

/// Parses `<prefix>_<body>` for one kind.
fn parse_prefixed(kind: IdKind, text: &str) -> Result<Uuid, IdError> {
    let wrong = IdError::WrongPrefix {
        kind: kind.name,
        expected: kind.prefix,
    };
    let (prefix, body) = text.rsplit_once('_').ok_or(wrong.clone())?;
    if prefix != kind.prefix {
        return Err(wrong);
    }
    decode_body(body).ok_or(IdError::Malformed { kind: kind.name })
}

/// Whether `text` has the form of an id of any prefix, present or future: one or more ASCII letters, `_`, then
/// exactly 26 characters of the id alphabet, in either case (`tenancy.md` section 3 rule 2). A name in this form is
/// refused, so `{ws}` in a path and the CLI can take a name or an id for ever.
#[must_use]
pub fn has_id_form(text: &str) -> bool {
    let Some((prefix, body)) = text.split_once('_') else {
        return false;
    };
    !prefix.is_empty()
        && prefix.bytes().all(|b| b.is_ascii_alphabetic())
        && body.len() == ID_BODY_LEN
        && body
            .bytes()
            .all(|b| decode_char(b.to_ascii_lowercase()).is_some())
}

macro_rules! ids {
    ($( $(#[$meta:meta])* $ty:ident => $prefix:literal, $name:literal; )*) => {
        /// The prefix list: every resource id kind and its prefix, in one place. A test refuses a duplicate prefix
        /// or kind. A module that adds a resource adds one line to the `ids!` call here.
        pub const ID_KINDS: &[IdKind] = &[$( IdKind { name: $name, prefix: $prefix } ),*];

        $(
            $(#[$meta])*
            #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
            pub struct $ty(Uuid);

            impl PlatformId for $ty {
                const KIND: IdKind = IdKind { name: $name, prefix: $prefix };

                fn from_uuid(uuid: Uuid) -> Self {
                    Self(uuid)
                }

                fn as_uuid(&self) -> Uuid {
                    self.0
                }
            }

            impl fmt::Display for $ty {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    let mut body = [0u8; ID_BODY_LEN];
                    encode_body(self.0, &mut body);
                    f.write_str($prefix)?;
                    f.write_str("_")?;
                    // The body is ASCII from ID_ALPHABET, so it is always valid UTF-8.
                    f.write_str(std::str::from_utf8(&body).map_err(|_| fmt::Error)?)
                }
            }

            impl fmt::Debug for $ty {
                fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    fmt::Display::fmt(self, f)
                }
            }

            impl FromStr for $ty {
                type Err = IdError;

                fn from_str(text: &str) -> Result<Self, IdError> {
                    parse_prefixed(<Self as PlatformId>::KIND, text).map(Self)
                }
            }

            impl Serialize for $ty {
                fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                    serializer.collect_str(self)
                }
            }

            impl utoipa::PartialSchema for $ty {
                fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
                    id_schema(<Self as PlatformId>::KIND)
                }
            }

            impl utoipa::ToSchema for $ty {
                fn name() -> std::borrow::Cow<'static, str> {
                    std::borrow::Cow::Borrowed(stringify!($ty))
                }
            }

            impl<'de> Deserialize<'de> for $ty {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                    deserializer.deserialize_str(IdVisitor::<$ty>(std::marker::PhantomData))
                }
            }
        )*
    };
}

/// The regular expression of an id body's characters: [`ID_ALPHABET`] as a class.
pub const ID_BODY_CLASS: &str = "[0-9a-hjkmnp-tv-z]";

/// An id's schema in the documents: a string with its prefix and body as a pattern. The body's first character is
/// `0` to `7`: 26 characters of 5 bits carry 130 bits, and an id is 128 ([`decode_body`] refuses a larger first
/// digit), so the pattern admits only bodies the parser takes.
fn id_schema(kind: IdKind) -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::String)
        .description(Some(format!("A {} id.", kind.name)))
        .pattern(Some(format!(
            "^{}_[0-7]{ID_BODY_CLASS}{{{}}}$",
            kind.prefix,
            ID_BODY_LEN - 1
        )))
        .examples([kind.format(Uuid::from_u128(0x0193_5c6e_8f10_7a3b_9c2d_4e5f_6a7b_8c9d))])
        .build()
        .into()
}

/// Deserializes any id type from its string form.
struct IdVisitor<T>(std::marker::PhantomData<T>);

impl<T: PlatformId> Visitor<'_> for IdVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "a {} id `{}_<26 characters>`",
            T::KIND.name,
            T::KIND.prefix
        )
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<T, E> {
        text.parse().map_err(E::custom)
    }
}

ids! {
    /// An organization.
    OrgId => "org", "organization";
    /// A workspace.
    WorkspaceId => "ws", "workspace";
    /// A long-running operation of either table, `operations` or `org_operations` (`api.md` section 3).
    OperationId => "op", "operation";
    /// A person, a member of an organization (the prefix is ours, ID1-5).
    PersonId => "usr", "person";
    /// A service principal (the prefix is ours, ID1-5).
    ServicePrincipalId => "sp", "service principal";
    /// A team of people (the prefix is ours, ID1-5).
    TeamId => "team", "team";
    /// A signed-in session (the prefix is ours, SH1-1).
    SessionId => "ses", "session";
    /// A personal, service or CLI token (the prefix is ours, SH1-1). The id names the token; the secret is never
    /// an id.
    TokenId => "tok", "token";
    /// A credential of a person: a password, a passkey, a one-time code or the recovery codes
    /// (the prefix is ours, SH1-1).
    CredentialId => "cred", "credential";
    /// An agent's credential: a client id and a secret (the prefix is ours). An agent itself is a service principal,
    /// `sp_...`.
    AgentCredentialId => "agc", "agent credential";
    /// A program that registered itself to sign a person in to MCP (the prefix is ours).
    McpClientId => "mcpc", "MCP client";
    /// A proposal (the prefix is ours).
    ProposalId => "prp", "proposal";
    /// A term, relationship or verified query of a workspace's context (the prefix is ours).
    ContextItemId => "ctx", "context item";
    /// A connection to an external system.
    ConnectionId => "con", "connection";
    /// A replication slot of a connection, recorded so that it can be watched.
    CdcSlotId => "slot", "replication slot";
    /// A stream of changes: one table of a source, as a pipeline reads it.
    IngestStreamId => "ist", "ingest stream";
    /// A request to copy a stream's table again from the start.
    ResyncRequestId => "rsr", "resync request";
    /// A storage credential: the cloud identity that reaches a customer's storage.
    StorageCredentialId => "scr", "storage credential";
    /// An external location: a folder of a customer's storage.
    ExternalLocationId => "xlc", "external location";
    /// An organization's OIDC provider (the prefix is ours, SH1-1).
    OidcProviderId => "idp", "oidc provider";
    /// One grant row of a workspace or of the organization (the prefix is ours, SH1-1).
    GrantId => "grt", "grant";
    /// A job.
    JobId => "job", "job";
    /// A job's trigger.
    TriggerId => "trg", "job trigger";
    /// A run of a job.
    RunId => "run", "run";
    /// A pipeline.
    PipelineId => "pl", "pipeline";
    /// One kept version of a pipeline.
    PipelineVersionId => "plv", "pipeline version";
    /// A run of a pipeline.
    PipelineUpdateId => "plu", "pipeline run";
    /// A catalog.
    CatalogId => "cat", "catalog";
    /// A table.
    TableId => "tbl", "table";
    /// A volume.
    VolumeId => "vol", "volume";
    /// A file of a volume, kept across moves.
    FileId => "fil", "file";
    /// A write handle of a file: one upload or one write.
    FileWriteHandleId => "fwh", "file write handle";
    /// A webhook endpoint (`api.md` section 8a).
    WebhookId => "whk", "webhook";
    /// A statement of the temporary statement routes (the prefix is ours, HQ1-1).
    StatementId => "stmt", "statement";
    /// A shared query result (the prefix is ours).
    ResultShareId => "rsh", "result share";
    /// A compute (the prefix is ours, CM-T11).
    ComputeId => "cmp", "compute";
    /// A budget of a workspace (CO-1; the prefix is ours).
    BudgetId => "bud", "budget";
    /// A saved query (the prefix is ours, DB-1).
    SavedQueryId => "sqry", "saved query";
    /// A dashboard (the prefix is ours, DB-1).
    DashboardId => "dash", "dashboard";
    /// An alert on a saved query (the prefix is ours, DB-1); an alert rule of the workspace's health is another kind.
    AlertId => "alert", "alert";
    /// A backup of a self-hosted install (the prefix is ours).
    BackupId => "bkp", "backup";
    /// A sandbox: the place a notebook's kernel or a job's task runs in.
    SandboxId => "sbx", "sandbox";
    /// A deployment of a project to a target. The prefix is ours.
    ProjectDeploymentId => "dep", "project deployment";
    /// A person's session for one notebook.
    NotebookSessionId => "nbs", "notebook session";
    /// A kernel of a notebook session.
    KernelId => "krn", "kernel";
    /// A plan of a project for a target, which a deployment applies. The prefix is ours.
    ProjectPlanId => "pln", "project plan";
    /// A zero-copy branch (the catalog's `branches`; the prefix is ours, C2).
    BranchId => "br", "branch";
    /// A trust rule of a service principal: what an outside token must show to be exchanged for one of its tokens
    /// (ID2-1; the prefix is ours).
    TrustRuleId => "trl", "trust rule";
    /// A governed tag of a workspace: a key with its allowed values, assigned to securables and their columns (ID2-3;
    /// the prefix is ours).
    TagId => "tag", "tag";
    /// An assignment of a governed tag to an object or one of its columns (ID2-3; the prefix is ours).
    TagAssignmentId => "tga", "tag assignment";
    /// A compute policy of a workspace. The prefix is ours.
    ComputePolicyId => "cpl", "compute policy";
    /// A token a registered compute reports its queries with. The prefix is ours.
    ReportTokenId => "crt", "report token";
    /// A backfill of a job.
    BackfillId => "bf", "backfill";
    /// A mask or row filter of a governed tag (ID2-4; the prefix is ours).
    TagPolicyId => "tgp", "tag policy";
    /// A person's copy of a Git repository.
    GitCopyId => "gcp", "git copy";
    /// One operation on a Git copy.
    GitOperationId => "gop", "git operation";
    /// A person's request for verbs on an object. The prefix is ours.
    AccessRequestId => "arq", "access request";
    /// A notice to a person. The prefix is ours.
    NoticeId => "ntc", "notice";
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    const SAMPLE: Uuid = Uuid::from_u128(0x0191_5f6e_2a3b_7c4d_8e9f_a0b1_c2d3_e4f5);

    #[test]
    fn the_documented_pattern_is_the_alphabet() {
        let class = ID_BODY_CLASS
            .strip_prefix('[')
            .and_then(|c| c.strip_suffix(']'))
            .map(str::as_bytes)
            .unwrap_or_default();
        let mut expanded = Vec::new();
        let mut i = 0;
        while i < class.len() {
            if i + 2 < class.len() && class[i + 1] == b'-' {
                expanded.extend(class[i]..=class[i + 2]);
                i += 3;
            } else {
                expanded.push(class[i]);
                i += 1;
            }
        }
        assert_eq!(expanded, ID_ALPHABET.to_vec());
        let schema = serde_json::to_value(<JobId as utoipa::PartialSchema>::schema()).ok();
        let pattern = schema.as_ref().and_then(|s| s["pattern"].as_str());
        assert_eq!(pattern, Some("^job_[0-7][0-9a-hjkmnp-tv-z]{25}$"));
    }

    #[test]
    fn a_kind_formats_as_its_typed_id_does() {
        let uuid = Uuid::from_u128(0x0193_5c6e_8f10_7a3b_9c2d_4e5f_6a7b_8c9d);
        let kind = IdKind::named("workspace");
        assert_eq!(kind, Some(WorkspaceId::KIND));
        assert_eq!(
            kind.map(|k| k.format(uuid)),
            Some(WorkspaceId::from_uuid(uuid).to_string())
        );
        assert_eq!(IdKind::named("nothing"), None);
    }

    #[test]
    fn prefixes_and_kinds_are_unique() {
        let mut prefixes = HashSet::new();
        let mut names = HashSet::new();
        for kind in ID_KINDS {
            assert!(
                prefixes.insert(kind.prefix),
                "duplicate id prefix `{}`",
                kind.prefix
            );
            assert!(names.insert(kind.name), "duplicate id kind `{}`", kind.name);
        }
    }

    #[test]
    fn prefixes_are_lower_case_letters() {
        for kind in ID_KINDS {
            assert!(
                !kind.prefix.is_empty() && kind.prefix.bytes().all(|b| b.is_ascii_lowercase()),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn round_trip_and_form() {
        let id = WorkspaceId::from_uuid(SAMPLE);
        let text = id.to_string();
        assert!(text.starts_with("ws_"));
        assert_eq!(text.len(), 3 + ID_BODY_LEN);
        assert!(!text.contains(':'), "an id never contains `:`");
        assert!(has_id_form(&text));
        assert_eq!(text.parse::<WorkspaceId>(), Ok(id));
        assert_eq!(id.as_uuid(), SAMPLE);
    }

    #[test]
    fn extremes_round_trip() {
        for value in [0u128, u128::MAX, 1, 1 << 127] {
            let id = JobId::from_uuid(Uuid::from_u128(value));
            assert_eq!(id.to_string().parse::<JobId>(), Ok(id));
        }
        assert_eq!(
            JobId::from_uuid(Uuid::nil()).to_string(),
            "job_00000000000000000000000000"
        );
        assert_eq!(
            JobId::from_uuid(Uuid::max()).to_string(),
            "job_7zzzzzzzzzzzzzzzzzzzzzzzzz"
        );
    }

    #[test]
    fn order_of_text_follows_order_of_uuid() {
        let a = RunId::from_uuid(Uuid::from_u128(5));
        let b = RunId::from_uuid(Uuid::from_u128(1 << 100));
        assert!(a < b);
        assert!(a.to_string() < b.to_string());
    }

    #[test]
    fn wrong_prefix_is_refused() {
        let job = JobId::from_uuid(SAMPLE).to_string();
        assert_eq!(
            job.parse::<RunId>(),
            Err(IdError::WrongPrefix {
                kind: "run",
                expected: "run"
            })
        );
        assert!(matches!(
            "nounderscore".parse::<RunId>(),
            Err(IdError::WrongPrefix { .. })
        ));
        assert!(matches!(
            format!("x{job}").parse::<JobId>(),
            Err(IdError::WrongPrefix { .. })
        ));
    }

    #[test]
    fn malformed_body_is_refused() {
        let good = OrgId::from_uuid(SAMPLE).to_string();
        let malformed = |text: &str| {
            text.parse::<OrgId>()
                == Err(IdError::Malformed {
                    kind: "organization",
                })
        };
        assert!(
            malformed(&good.to_uppercase().replacen("ORG", "org", 1)),
            "upper case body"
        );
        assert!(malformed(&good[..good.len() - 1]), "short body");
        assert!(malformed(&format!("{good}0")), "long body");
        assert!(
            malformed("org_8zzzzzzzzzzzzzzzzzzzzzzzzz"),
            "more than 128 bits"
        );
        assert!(
            malformed("org_0000000000000000000000000i"),
            "letter outside the alphabet"
        );
        assert!(malformed("org_"), "empty body");
    }

    #[test]
    fn the_schema_pattern_admits_the_first_digits_the_parser_takes() {
        // The pattern's first-character class is `[0-7]`: the largest such body parses, every body opening with a
        // larger digit is refused, so a value the document allows is never a `malformed ... id` (live scan ST202).
        let schema = serde_json::to_value(<OrgId as utoipa::PartialSchema>::schema()).ok();
        let pattern = schema.as_ref().and_then(|s| s["pattern"].as_str());
        assert_eq!(pattern, Some("^org_[0-7][0-9a-hjkmnp-tv-z]{25}$"));
        let tail = "z".repeat(ID_BODY_LEN - 1);
        for first in ID_ALPHABET.iter().map(|&b| char::from(b)) {
            let parsed = format!("org_{first}{tail}").parse::<OrgId>();
            assert_eq!(parsed.is_ok(), first <= '7', "first body character {first}");
        }
    }

    #[test]
    fn serde_uses_the_text_form() {
        let id = TeamId::from_uuid(SAMPLE);
        let json = serde_json::to_string(&id).unwrap_or_default();
        assert_eq!(json, format!("\"{id}\""));
        assert_eq!(serde_json::from_str::<TeamId>(&json).ok(), Some(id));
        assert!(serde_json::from_str::<WorkspaceId>(&json).is_err());
    }

    #[test]
    fn id_form_covers_future_prefixes_and_any_case() {
        assert!(has_id_form("zz_0000000000000000000000000a"));
        assert!(has_id_form("WS_0000000000000000000000000A"));
        assert!(!has_id_form("ws_000000000000000000000000"), "25 characters");
        assert!(
            !has_id_form("ws_0000000000000000000000000i"),
            "not the alphabet"
        );
        assert!(
            !has_id_form("w1_00000000000000000000000000"),
            "digit in the prefix"
        );
        assert!(!has_id_form("_00000000000000000000000000"), "no prefix");
        assert!(!has_id_form("analytics"));
        assert!(!has_id_form("team_east"));
    }
}
