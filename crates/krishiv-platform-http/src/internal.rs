// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who may call an internal route, and how the caller is proven (API1-5).
//!
//! `platformd` has two internal listeners besides the public one and the ops one. The **program-internal**
//! listener (`/internal/v1/`) is called by programs: `krishiv-dataplane`, `krishiv-router`, a node-level
//! `krishiv-collector` and other `platformd` roles. The **compute-internal** listener (`/internal/compute/v1/`) is
//! called by computes, by the collector in a member's pod and by sandboxes, each with an internal token of its own
//! (the internal-token row).
//!
//! Every internal route declares, in its [`crate::RouteEntry`], the [`CallerKind`]s that may call it and the
//! [`Object`] a caller may name: the declaration is data, [`crate::RouteTable::new`] refuses an internal entry
//! without one, and `krishiv_platform_api::ApiRouter::mount` puts the check of this module in front of every internal
//! handler. The check runs before the handler: a caller of a kind the entry does not list is `403
//! permission_denied`; a caller of a listed kind naming an object that is not its own is `404 not_found` (hidden
//! means absent); a request without a valid credential is `401 unauthenticated`.
//!
//! How the caller is proven is an [`InternalAuth`]: on the compute-internal listener, an ES256 token of the
//! compute-internal audience whose claims [`InternalClaims::caller`] reads (the signature is checked by the
//! identity module's verifier, ID0-1, through [`VerifyToken`]); on the program-internal listener, the peer of a
//! Unix socket on one machine ([`PeerPrograms`]), and a client certificate on the other forms of install
//! ([`CertPrograms`]). A connection to the TCP program listener without a client certificate is a
//! [`CallerKind::Bootstrap`] caller: only the route that issues a program its certificate admits it.
//!
//! The kinds and values here are closed lists ([`Program`], [`Profile`], [`Workload`]): a value is added here
//! first, never invented by a caller. Phase 1 has no sandbox: no route lists a sandbox kind, so every sandbox
//! token is refused everywhere (the generated test's sandbox rows are refusals only).

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use axum::extract::rejection::RawPathParamsRejection;
use axum::extract::{RawPathParams, Request};
use axum::http::{HeaderMap, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, WorkspaceId};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::respond::HttpError;
use crate::route::{Listener, RouteEntry};

mod cert;

pub use cert::{CertPrograms, PeerLeaf};

/// The audience of every internal token: accepted on the compute-internal listener and nowhere else. A person's
/// workspace token (`krishiv:ws:<workspace>`) is refused there. *The text is mine: the identity spec names the
/// audience without spelling it; the identity module mints it from this constant.*
pub const COMPUTE_INTERNAL_AUDIENCE: &str = "krishiv:internal:compute";

/// A program that calls the program-internal listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Program {
    /// Another role of `platformd` (`--only <role>`).
    Platformd,
    /// `krishiv-dataplane`.
    Dataplane,
    /// `krishiv-router`.
    Router,
    /// `krishiv-collector` running as a node-level reader (the collector in a member's pod is
    /// [`CallerKind::Collector`] on the compute-internal listener).
    Collector,
}

impl Program {
    /// Every program, in declaration order.
    pub const ALL: &[Self] = &[
        Self::Platformd,
        Self::Dataplane,
        Self::Router,
        Self::Collector,
    ];

    /// The program's name, as a certificate's subject and the configuration write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Platformd => "platformd",
            Self::Dataplane => "krishiv-dataplane",
            Self::Router => "krishiv-router",
            Self::Collector => "krishiv-collector",
        }
    }

    /// The roles the bootstrap route may issue this program a certificate for: a closed list, the roles the route
    /// declarations use. `platformd` has none: its leaf is the principal the members' engines trust, and the
    /// bootstrap never issues it.
    #[must_use]
    pub const fn bootstrap_roles(self) -> &'static [&'static str] {
        match self {
            Self::Platformd => &[],
            Self::Dataplane => &["default", "external", "files", "platform-mcp", "relay"],
            Self::Router | Self::Collector => &["default"],
        }
    }
}

impl fmt::Display for Program {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Program {
    type Err = ClaimProblem;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|p| p.as_str() == text)
            .ok_or_else(|| ClaimProblem::new(format!("`{text}` is not a program")))
    }
}

/// A sandbox's profile (`sandboxes.md` section 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Profile {
    /// A notebook kernel; its token names the person it belongs to.
    Session,
    /// An agent's code sandbox (phase 3).
    Exec,
    /// An app replica or a worker (phase 3).
    Service,
    /// One attempt of a job's task (as the job's `run_as` principal), or one Git operation (as its person).
    Task,
}

impl Profile {
    /// Every profile.
    pub const ALL: &[Self] = &[Self::Session, Self::Exec, Self::Service, Self::Task];

    /// The claim's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Exec => "exec",
            Self::Service => "service",
            Self::Task => "task",
        }
    }

    fn parse(text: &str) -> Result<Self, ClaimProblem> {
        Self::ALL
            .iter()
            .copied()
            .find(|p| p.as_str() == text)
            .ok_or_else(|| ClaimProblem::new(format!("`{text}` is not a sandbox profile")))
    }
}

/// The closed list of workload values ((7), (10)). A value is set only by the module of `platformd` that owns
/// it, in its own call to the manager that writes the token; no public route can name one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Workload {
    /// Sarathi's worker: a `service` sandbox, one per results-allowed workspace.
    SarathiWorker,
    /// The OAuth refresher: a `service` sandbox, one per workspace.
    OauthRefresher,
    /// The cloud's storage meter: a compute the metering module starts (the only workload on a compute's token).
    StorageMeter,
}

impl Workload {
    /// Every value.
    pub const ALL: &[Self] = &[
        Self::SarathiWorker,
        Self::OauthRefresher,
        Self::StorageMeter,
    ];

    /// The claim's value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SarathiWorker => "sarathi-worker",
            Self::OauthRefresher => "oauth-refresher",
            Self::StorageMeter => "storage-meter",
        }
    }

    /// Whether a token of this holder may carry the value: the storage meter on a compute's, the other two on a
    /// `service` sandbox's.
    #[must_use]
    pub const fn fits(self, holder: Holder) -> bool {
        match self {
            Self::StorageMeter => matches!(holder, Holder::Compute),
            Self::SarathiWorker | Self::OauthRefresher => {
                matches!(holder, Holder::Sandbox(Profile::Service))
            }
        }
    }

    fn parse(text: &str) -> Result<Self, ClaimProblem> {
        Self::ALL
            .iter()
            .copied()
            .find(|w| w.as_str() == text)
            .ok_or_else(|| ClaimProblem::new(format!("`{text}` is not a workload")))
    }
}

/// What holds a token, for [`Workload::fits`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// A compute's member.
    Compute,
    /// The collector in a member's pod.
    Collector,
    /// A sandbox of a profile.
    Sandbox(Profile),
    /// A member acting for a statement's owner: it carries no workload.
    Statement,
}

/// A kind of caller an internal route admits: data in the route entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallerKind {
    /// A program; with a role, only that role of it (`platformd`'s `platform-mcp`, the data plane's `files`).
    /// Program-internal listener.
    Program {
        /// The program.
        program: Program,
        /// The role, or any role of the program.
        role: Option<&'static str>,
    },
    /// A compute's member; with a workload, only a member whose token carries it. Compute-internal listener.
    Compute {
        /// The workload the token must carry, or any.
        workload: Option<Workload>,
    },
    /// The collector in a member's pod. Compute-internal listener.
    Collector,
    /// A sandbox of a profile; with a workload, only one whose token carries it. Compute-internal listener.
    Sandbox {
        /// The profile.
        profile: Profile,
        /// The workload the token must carry, or any.
        workload: Option<Workload>,
    },
    /// A connection to the TCP program listener without a client certificate: only the route that issues a
    /// program its certificate declares it, as its one kind. Program-internal listener.
    Bootstrap,
}

impl CallerKind {
    /// The listener this kind calls.
    #[must_use]
    pub const fn listener(self) -> Listener {
        match self {
            Self::Program { .. } | Self::Bootstrap => Listener::ProgramInternal,
            Self::Compute { .. } | Self::Collector | Self::Sandbox { .. } => {
                Listener::ComputeInternal
            }
        }
    }

    /// Whether `caller` is of this kind.
    #[must_use]
    pub fn admits(self, caller: &InternalCaller) -> bool {
        match (self, caller) {
            (Self::Program { program, role }, InternalCaller::Program(p)) => {
                p.program == program && role.is_none_or(|r| r == p.role)
            }
            (Self::Compute { workload }, InternalCaller::Token(t)) => {
                t.kind == TokenKind::Compute && (workload.is_none() || workload == t.workload)
            }
            (Self::Collector, InternalCaller::Token(t)) => t.kind == TokenKind::Collector,
            (Self::Bootstrap, InternalCaller::Bootstrap) => true,
            (Self::Sandbox { profile, workload }, InternalCaller::Token(t)) => {
                t.kind == TokenKind::Sandbox(profile)
                    && (workload.is_none() || workload == t.workload)
            }
            _ => false,
        }
    }

    /// A problem with the declaration itself: a workload this holder never carries, an empty role.
    fn problem(self) -> Option<String> {
        match self {
            Self::Program { role: Some(r), .. } if !is_role(r) => Some(format!(
                "the role `{r}` is lower case letters, digits and hyphens"
            )),
            Self::Compute { workload: Some(w) } if !w.fits(Holder::Compute) => Some(format!(
                "a compute's token never carries the workload `{}`",
                w.as_str()
            )),
            Self::Sandbox {
                profile,
                workload: Some(w),
            } if !w.fits(Holder::Sandbox(profile)) => Some(format!(
                "a `{}` sandbox's token never carries the workload `{}`",
                profile.as_str(),
                w.as_str()
            )),
            _ => None,
        }
    }

    /// The kind as the internal document writes it (`compute`, `sandbox:service:sarathi-worker`,
    /// `program:platformd:platform-mcp`).
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Program { program, role } => match role {
                Some(r) => format!("program:{program}:{r}"),
                None => format!("program:{program}"),
            },
            Self::Compute { workload } => match workload {
                Some(w) => format!("compute:{}", w.as_str()),
                None => "compute".to_owned(),
            },
            Self::Collector => "collector".to_owned(),
            Self::Bootstrap => "bootstrap".to_owned(),
            Self::Sandbox { profile, workload } => match workload {
                Some(w) => format!("sandbox:{}:{}", profile.as_str(), w.as_str()),
                None => format!("sandbox:{}", profile.as_str()),
            },
        }
    }
}

/// The object an internal caller may name. The check compares the path parameter with the caller's own claim
/// before the handler runs. Only that one parameter is checked: any other one (`{connection}`, `{name}`) is
/// bounded by the handler within the checked object (a connection of the caller's own workspace).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Object {
    /// The route names nothing in its path (the table refuses it on a path with a parameter): it acts on the
    /// caller itself (`records:ingest` takes the member from the token).
    Itself,
    /// The workspace in the path parameter `param` (`ws_...`) must be the token's workspace.
    OwnWorkspace {
        /// The path parameter.
        param: &'static str,
    },
    /// The member in `param` (its UUID) must be the token's member.
    OwnMember {
        /// The path parameter.
        param: &'static str,
    },
    /// The sandbox in `param` (its UUID) must be the token's sandbox.
    OwnSandbox {
        /// The path parameter.
        param: &'static str,
    },
    /// A program role that serves every organization: what it names is bounded by the handler's own check,
    /// which the sentence states (`the principal the platform MCP verified holds an unexpired mcp row`). Program
    /// callers only; the generated test cannot check it, so the handler's tests must.
    CheckedByHandler(&'static str),
}

impl Object {
    /// The path parameter the check reads, if any.
    #[must_use]
    pub const fn param(self) -> Option<&'static str> {
        match self {
            Self::OwnWorkspace { param }
            | Self::OwnMember { param }
            | Self::OwnSandbox { param } => Some(param),
            Self::Itself | Self::CheckedByHandler(_) => None,
        }
    }

    /// The object as the internal document writes it.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Itself => "itself".to_owned(),
            Self::OwnWorkspace { param } => format!("own workspace `{{{param}}}`"),
            Self::OwnMember { param } => format!("own member `{{{param}}}`"),
            Self::OwnSandbox { param } => format!("own sandbox `{{{param}}}`"),
            Self::CheckedByHandler(what) => format!("checked by the handler: {what}"),
        }
    }

    /// Whether `caller` may name `value` (the raw path parameter) as this object.
    fn allows(self, caller: &InternalCaller, value: Option<&str>) -> bool {
        let token = match caller {
            InternalCaller::Token(t) => Some(t),
            InternalCaller::Program(_) | InternalCaller::Bootstrap => None,
        };
        match self {
            Self::Itself => true,
            Self::CheckedByHandler(_) => matches!(caller, InternalCaller::Program(_)),
            Self::OwnWorkspace { .. } => token.is_some_and(|t| {
                value
                    .and_then(|v| WorkspaceId::from_str(v).ok())
                    .is_some_and(|ws| ws.as_uuid() == t.workspace_id)
            }),
            Self::OwnMember { .. } => token.is_some_and(|t| {
                matches!(t.kind, TokenKind::Compute | TokenKind::Collector)
                    && parse_uuid(value) == Some(t.holder_id)
            }),
            Self::OwnSandbox { .. } => token.is_some_and(|t| {
                matches!(t.kind, TokenKind::Sandbox(_)) && parse_uuid(value) == Some(t.holder_id)
            }),
        }
    }
}

fn parse_uuid(value: Option<&str>) -> Option<Uuid> {
    value.and_then(|v| Uuid::try_parse(v).ok())
}

/// The rules an internal entry breaks (for [`crate::RouteTable::new`]).
pub(crate) fn entry_problems(entry: &RouteEntry) -> Vec<String> {
    let mut rules = Vec::new();
    let internal = matches!(
        entry.listener,
        Listener::ProgramInternal | Listener::ComputeInternal
    );
    if !internal {
        if !entry.callers.is_empty() || entry.object.is_some() {
            rules.push("only an internal entry declares caller kinds and an object".to_owned());
        }
        return rules;
    }
    let root = match entry.listener {
        Listener::ProgramInternal => "/internal/v1/",
        _ => "/internal/compute/v1/",
    };
    if !(entry.path.starts_with(root) && entry.path.len() > root.len()) {
        rules.push(format!("a path of this listener is under `{root}`"));
    }
    if entry.callers.is_empty() {
        rules.push("an internal entry declares its caller kinds (TA4.20)".to_owned());
    }
    for (i, kind) in entry.callers.iter().enumerate() {
        if kind.listener() != entry.listener {
            rules.push(format!(
                "the caller kind `{}` does not call this listener",
                kind.label()
            ));
        }
        if let Some(problem) = kind.problem() {
            rules.push(problem);
        }
        if entry.callers[..i].contains(kind) {
            rules.push(format!(
                "the caller kind `{}` is listed twice",
                kind.label()
            ));
        }
    }
    if entry.callers.contains(&CallerKind::Bootstrap) {
        if entry.callers.len() > 1 {
            rules.push("the bootstrap kind is its entry's only caller kind".to_owned());
        }
        if entry.object != Some(Object::Itself) {
            rules.push(
                "a bootstrap caller names nothing: its entry's object is `Itself`".to_owned(),
            );
        }
    }
    match entry.object {
        None => rules.push("an internal entry declares the object its caller may name".to_owned()),
        Some(object) => {
            if let Some(param) = object.param()
                && !entry.path.contains(&format!("{{{param}}}"))
            {
                rules.push(format!(
                    "the object's parameter `{{{param}}}` is not in the path"
                ));
            }
            let tokens = entry
                .callers
                .iter()
                .any(|k| k.listener() == Listener::ComputeInternal);
            let programs = entry
                .callers
                .iter()
                .any(|k| k.listener() == Listener::ProgramInternal);
            match object {
                Object::CheckedByHandler(what) => {
                    if tokens {
                        rules.push(
                            "a token caller names its own object: `CheckedByHandler` is for program callers"
                                .to_owned(),
                        );
                    }
                    if what.trim().is_empty() {
                        rules.push("`CheckedByHandler` says what the handler checks".to_owned());
                    }
                }
                Object::OwnWorkspace { .. }
                | Object::OwnMember { .. }
                | Object::OwnSandbox { .. } => {
                    if programs {
                        rules.push(
                            "a program has no own workspace, member or sandbox: name what the handler checks"
                                .to_owned(),
                        );
                    }
                }
                Object::Itself => {
                    // A route that names something in its path declares which object it is: `Itself` would
                    // let any caller of the kind name anything there.
                    if entry.path.contains('{') {
                        rules.push(
                            "a route with a path parameter declares which object it names: `Itself` is for a \
                             path without one"
                                .to_owned(),
                        );
                    }
                }
            }
            let sandboxes = entry
                .callers
                .iter()
                .any(|k| matches!(k, CallerKind::Sandbox { .. }));
            let members = entry
                .callers
                .iter()
                .any(|k| matches!(k, CallerKind::Compute { .. } | CallerKind::Collector));
            if matches!(object, Object::OwnMember { .. }) && sandboxes {
                rules.push(
                    "a sandbox has no member: `OwnMember` admits computes and collectors"
                        .to_owned(),
                );
            }
            if matches!(object, Object::OwnSandbox { .. }) && members {
                rules.push("a member is no sandbox: `OwnSandbox` admits sandboxes".to_owned());
            }
        }
    }
    rules
}

fn is_role(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// What a token's holder is, as its claims say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    /// A compute's member.
    Compute,
    /// The collector in a member's pod.
    Collector,
    /// A sandbox of a profile.
    Sandbox(Profile),
    /// A member acting for the owner of one statement: the token the compute-internal token route gives for a
    /// statement assertion (C-6). Only the Iceberg routes' act-as check takes it; no [`CallerKind`] admits it, so
    /// every route of the table refuses it.
    Statement,
}

/// What a `statement` token names besides its member: the statement and the principal it acts for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatementClaim {
    /// The statement's id.
    pub statement_id: Uuid,
    /// The statement's owner, whom the member acts for.
    pub principal_id: Uuid,
}

/// A program, proven by its certificate's subject or by its socket peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramCaller {
    /// The program.
    pub program: Program,
    /// Its role (`platformd`'s `--only` role; `default` for a program with one role).
    pub role: String,
    /// The install it belongs to. The socket's proof sets the install's own; the client-certificate proof
    /// (not built yet) must compare the certificate subject's install with this install's and refuse
    /// another.
    pub install_id: Uuid,
}

/// A compute, a collector or a sandbox, proven by its internal token: the claims of the identity spec's
/// internal-token row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenCaller {
    /// What holds the token.
    pub kind: TokenKind,
    /// The member's id for a compute or a collector, the sandbox's id for a sandbox.
    pub holder_id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The organization.
    pub org_id: Uuid,
    /// The workload, if the owning module set one.
    pub workload: Option<Workload>,
    /// For a `session` sandbox, the person the kernel belongs to; no other holder has one.
    pub person_id: Option<Uuid>,
    /// For a `statement` token, its statement and principal; no other holder has one.
    pub statement: Option<StatementClaim>,
}

/// The proven caller of an internal route, put into the request's extensions by the check: a handler reads it
/// with `Extension<InternalCaller>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InternalCaller {
    /// A program (program-internal listener).
    Program(ProgramCaller),
    /// A token holder (compute-internal listener).
    Token(TokenCaller),
    /// A connection to the TCP program listener without a client certificate ([`CertPrograms`]); the Unix
    /// socket's proof never yields it.
    Bootstrap,
}

impl InternalCaller {
    /// The caller's kind, for a log line's cause (never its ids or role).
    const fn kind_word(&self) -> &'static str {
        match self {
            Self::Program(_) => "a program",
            Self::Token(_) => "a token holder",
            Self::Bootstrap => "a connection without a certificate",
        }
    }
}

/// Why a token's claims are not an internal caller's.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ClaimProblem(String);

impl ClaimProblem {
    fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }
}

/// The claims of an internal token (the identity spec's internal-token row), after the verifier has checked its
/// signature, issuer and expiry. The registered claims a verifier reads (`iss`, `exp`, `iat`, `nbf`, `jti`,
/// `sub`) are ignored here; every other field is one of these.
///
/// *The field names are mine: the spec lists the claims, not their names. The identity module's mint writes this
/// type, so the two never drift.*
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct InternalClaims {
    /// The audience: [`COMPUTE_INTERNAL_AUDIENCE`] (a string or a list holding it).
    pub aud: Audience,
    /// `compute`, `collector`, `sandbox` or `statement`.
    pub kind: String,
    /// A compute's or a collector's member.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_id: Option<Uuid>,
    /// A sandbox's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_id: Option<Uuid>,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The organization.
    pub org_id: Uuid,
    /// A sandbox's profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The workload, from the closed list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload: Option<String>,
    /// A `session` sandbox's person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub person_id: Option<Uuid>,
    /// A `statement` token's statement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement_id: Option<Uuid>,
    /// A `statement` token's principal: the statement's owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal_id: Option<Uuid>,
    /// Everything else; refused unless it is a registered claim.
    #[serde(flatten)]
    pub other: BTreeMap<String, Value>,
}

/// A JWT `aud`: one string or a list.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(untagged)]
pub enum Audience {
    /// One audience.
    One(String),
    /// Several.
    Many(Vec<String>),
}

impl Audience {
    /// Whether it is exactly the compute-internal audience. A token naming another audience beside it is refused
    /// too: an internal token has one audience, and a token good elsewhere as well is not one.
    #[must_use]
    pub fn is_compute_internal(&self) -> bool {
        match self {
            Self::One(a) => a == COMPUTE_INTERNAL_AUDIENCE,
            Self::Many(list) => list.len() == 1 && list[0] == COMPUTE_INTERNAL_AUDIENCE,
        }
    }
}

/// The registered JWT claims a verifier reads; the only claims beside [`InternalClaims`]' own.
const REGISTERED: &[&str] = &["iss", "sub", "exp", "iat", "nbf", "jti"];

impl InternalClaims {
    /// The caller the claims prove.
    ///
    /// # Errors
    /// [`ClaimProblem`] for another audience (a person's workspace token among them), an unknown kind, profile or
    /// workload, a claim the holder never carries (a member id on a sandbox, a person on anything but a `session`
    /// sandbox, a workload the holder never carries), a missing one, or an unknown claim.
    pub fn caller(&self) -> Result<TokenCaller, ClaimProblem> {
        if !self.aud.is_compute_internal() {
            return Err(ClaimProblem::new(
                "the token is not of the compute-internal audience",
            ));
        }
        if let Some(name) = self
            .other
            .keys()
            .find(|k| !REGISTERED.contains(&k.as_str()))
        {
            return Err(ClaimProblem::new(format!(
                "the claim `{name}` is not an internal token's"
            )));
        }
        let profile = self.profile.as_deref().map(Profile::parse).transpose()?;
        let (kind, holder) = match (self.kind.as_str(), profile) {
            ("compute", None) => (TokenKind::Compute, Holder::Compute),
            ("statement", None) => (TokenKind::Statement, Holder::Statement),
            ("collector", None) => (TokenKind::Collector, Holder::Collector),
            ("sandbox", Some(p)) => (TokenKind::Sandbox(p), Holder::Sandbox(p)),
            ("sandbox", None) => {
                return Err(ClaimProblem::new("a sandbox's token names its profile"));
            }
            ("compute" | "collector" | "statement", Some(_)) => {
                return Err(ClaimProblem::new("only a sandbox's token has a profile"));
            }
            (other, _) => return Err(ClaimProblem::new(format!("`{other}` is not a caller kind"))),
        };
        let holder_id = match (kind, self.member_id, self.sandbox_id) {
            (TokenKind::Compute | TokenKind::Collector | TokenKind::Statement, Some(m), None) => m,
            (TokenKind::Sandbox(_), None, Some(s)) => s,
            _ => {
                return Err(ClaimProblem::new(
                    "a member's token names its member and a sandbox's its sandbox, never both",
                ));
            }
        };
        let workload = self.workload.as_deref().map(Workload::parse).transpose()?;
        if let Some(w) = workload
            && !w.fits(holder)
        {
            return Err(ClaimProblem::new(format!(
                "this holder's token never carries the workload `{}`",
                w.as_str()
            )));
        }
        let session = kind == TokenKind::Sandbox(Profile::Session);
        if session != self.person_id.is_some() {
            return Err(ClaimProblem::new(
                "a `session` sandbox's token names its person, and no other token does",
            ));
        }
        let statement = match (kind, self.statement_id, self.principal_id) {
            (TokenKind::Statement, Some(statement_id), Some(principal_id)) => {
                Some(StatementClaim {
                    statement_id,
                    principal_id,
                })
            }
            (TokenKind::Statement, _, _) | (_, Some(_), _) | (_, _, Some(_)) => {
                return Err(ClaimProblem::new(
                    "a `statement` token names its statement and principal, and no other token does",
                ));
            }
            _ => None,
        };
        Ok(TokenCaller {
            kind,
            holder_id,
            workspace_id: self.workspace_id,
            org_id: self.org_id,
            workload,
            person_id: self.person_id,
            statement,
        })
    }
}

/// Checks a token's signature, issuer and expiry and gives its claims: the identity module's verifier (ID0-1),
/// configured with the `platform` issuer only.
pub trait VerifyToken: Send + Sync + 'static {
    /// The token's claims, or why it is refused (logged, never answered).
    ///
    /// # Errors
    /// Any reason the token is not valid.
    fn verify(&self, token: &str) -> Result<Value, String>;
}

/// Proves the caller of an internal request.
pub trait InternalAuth: Send + Sync + 'static {
    /// The caller, from the request's headers and its connection's extensions.
    ///
    /// # Errors
    /// `401 unauthenticated` when there is no credential or it is not valid.
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError>;
}

impl fmt::Debug for dyn InternalAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("InternalAuth")
    }
}

/// The compute-internal listener's proof: `Authorization: Bearer <internal token>`, verified by `V` and read by
/// [`InternalClaims::caller`].
#[derive(Debug, Clone)]
pub struct BearerTokens<V> {
    verifier: V,
}

impl<V: VerifyToken> BearerTokens<V> {
    /// Tokens verified by `verifier`.
    #[must_use]
    pub const fn new(verifier: V) -> Self {
        Self { verifier }
    }
}

impl<V: VerifyToken> InternalAuth for BearerTokens<V> {
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError> {
        let token =
            bearer(request.headers()).ok_or_else(|| unauthenticated("no internal token"))?;
        let claims = self
            .verifier
            .verify(token)
            .map_err(|_| unauthenticated("the token was refused"))?;
        let claims: InternalClaims = serde_json::from_value(claims)
            .map_err(|_| unauthenticated("the token's claims do not parse"))?;
        claims
            .caller()
            .map(InternalCaller::Token)
            .map_err(|_| unauthenticated("the token's claims are not an internal caller's"))
    }
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

/// The peer of a connection on the program-internal Unix socket: its user id, as the kernel gives it
/// (`SO_PEERCRED`). `krishiv_platform_api::serve::serve_unix` gives it to each request as `ConnectInfo<UnixPeer>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnixPeer {
    /// The peer process's user id, if the kernel gave one.
    pub uid: Option<u32>,
}

impl
    axum::extract::connect_info::Connected<
        axum::serve::IncomingStream<'_, tokio::net::UnixListener>,
    > for UnixPeer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, tokio::net::UnixListener>) -> Self {
        Self {
            uid: stream.io().peer_cred().ok().map(|c| c.uid()),
        }
    }
}

/// The program-internal listener's proof on one machine: the socket's mode lets only the programs' users
/// connect, and each user id is configured as one program role. A peer whose user is not configured, or a
/// request that did not come through the socket, is refused.
#[derive(Debug, Clone)]
pub struct PeerPrograms {
    install_id: Uuid,
    by_uid: BTreeMap<u32, (Program, String)>,
}

impl PeerPrograms {
    /// The programs of `install_id`, by their user ids.
    #[must_use]
    pub const fn new(install_id: Uuid, by_uid: BTreeMap<u32, (Program, String)>) -> Self {
        Self { install_id, by_uid }
    }
}

impl InternalAuth for PeerPrograms {
    fn caller(&self, request: &Request) -> Result<InternalCaller, ApiError> {
        let uid = request
            .extensions()
            .get::<axum::extract::ConnectInfo<UnixPeer>>()
            .and_then(|p| p.0.uid)
            .ok_or_else(|| unauthenticated("not a program socket's peer"))?;
        let (program, role) = self.by_uid.get(&uid).ok_or_else(|| {
            unauthenticated(
                Cause::new("the user ")
                    .number(usize::try_from(uid).unwrap_or(usize::MAX))
                    .words(" is not a program's"),
            )
        })?;
        Ok(InternalCaller::Program(ProgramCaller {
            program: *program,
            role: role.clone(),
            install_id: self.install_id,
        }))
    }
}

fn unauthenticated(cause: impl Into<Cause>) -> ApiError {
    ApiError::new(
        ErrorCode::Unauthenticated,
        "The request has no valid internal credential.",
    )
    .with_cause(cause)
}

/// The state of the check in front of one internal entry (the router of `krishiv-platform-api` builds one per
/// mounted internal entry).
#[derive(Clone)]
pub struct Check {
    /// The entry the check guards: its caller kinds and object.
    pub entry: &'static RouteEntry,
    /// How the listener proves its callers.
    pub auth: Arc<dyn InternalAuth>,
}

impl fmt::Debug for Check {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Check")
            .field("entry", &self.entry.path)
            .finish_non_exhaustive()
    }
}

/// The check in front of every internal handler: prove the caller, admit only the entry's kinds, allow only its
/// own object, then hand the [`InternalCaller`] to the handler.
pub async fn check(
    axum::extract::State(check): axum::extract::State<Check>,
    params: Result<RawPathParams, RawPathParamsRejection>,
    mut request: Request,
    next: Next,
) -> Response {
    let caller = match check.auth.caller(&request) {
        Ok(caller) => caller,
        Err(e) => return HttpError(e).into_response(),
    };
    let admitted = check.entry.callers.iter().any(|k| k.admits(&caller));
    let bootstrap_route = check.entry.callers.contains(&CallerKind::Bootstrap);
    if !admitted && (caller == InternalCaller::Bootstrap || bootstrap_route) {
        // A connection without a certificate has no credential for any other route; the bootstrap route takes no
        // certificate, so a caller with one (or a socket's peer) has none for it either.
        return HttpError(unauthenticated(
            Cause::new("")
                .words(caller.kind_word())
                .words(" on ")
                .words(check.entry.method.as_str())
                .words(" ")
                .words(check.entry.path),
        ))
        .into_response();
    }
    if !admitted {
        return HttpError(
            // The chain stays empty: the kinds a route admits are not told to the caller (customer code reaches
            // the compute-internal listener); the cause, logged beside the support id, names them.
            ApiError::permission_denied(
                "This caller may not call this route.",
                serde_json::json!([]),
            )
            .with_cause(
                check.entry.callers.iter().fold(
                    Cause::new("")
                        .words(caller.kind_word())
                        .words(" on ")
                        .words(check.entry.method.as_str())
                        .words(" ")
                        .words(check.entry.path)
                        .words("; admitted:"),
                    |cause, kind| cause.words(" ").plain(&kind.label()),
                ),
            ),
        )
        .into_response();
    }
    if let Some(object) = check.entry.object {
        let value = object.param().and_then(|p| {
            params
                .as_ref()
                .ok()?
                .iter()
                .find(|(name, _)| *name == p)
                .map(|(_, v)| v)
        });
        if !object.allows(&caller, value) {
            return HttpError(ApiError::not_found()).into_response();
        }
    }
    request.extensions_mut().insert(caller);
    next.run(request).await
}

/// One caller of every kind there is, for the generated test of TA6.10 ([`crate::RouteTable`]'s internal
/// entries are called with each): every program with the common roles and its own, a compute with and without each workload it may carry, a
/// collector, a sandbox of each profile with each workload it may carry, a statement token, and a connection
/// without a certificate. The token callers share `workspace_id`, `org_id` and `holder_id`, so the test can name
/// their own objects; the programs carry `install_id`.
#[must_use]
pub fn every_caller(
    install_id: Uuid,
    org_id: Uuid,
    workspace_id: Uuid,
    holder_id: Uuid,
) -> Vec<InternalCaller> {
    let token = |kind, workload, person_id| {
        InternalCaller::Token(TokenCaller {
            kind,
            holder_id,
            workspace_id,
            org_id,
            workload,
            person_id,
            statement: None,
        })
    };
    let mut all = Vec::new();
    for program in Program::ALL {
        // The three roles every program is tried with, and the program's own others: a role only one program can
        // hold is not a caller of the rest.
        let mut roles = vec!["default", "platform-mcp", "files"];
        for role in program.bootstrap_roles() {
            if !roles.contains(role) {
                roles.push(role);
            }
        }
        for role in roles {
            all.push(InternalCaller::Program(ProgramCaller {
                program: *program,
                role: role.to_owned(),
                install_id,
            }));
        }
    }
    let holders = [
        (TokenKind::Compute, Holder::Compute),
        (TokenKind::Collector, Holder::Collector),
    ]
    .into_iter()
    .chain(
        Profile::ALL
            .iter()
            .map(|p| (TokenKind::Sandbox(*p), Holder::Sandbox(*p))),
    );
    for (kind, holder) in holders {
        let person = (kind == TokenKind::Sandbox(Profile::Session)).then_some(holder_id);
        all.push(token(kind, None, person));
        for w in Workload::ALL.iter().filter(|w| w.fits(holder)) {
            all.push(token(kind, Some(*w), person));
        }
    }
    // A statement token, which every route of the table refuses (the Iceberg routes are not in the table).
    all.push(InternalCaller::Token(TokenCaller {
        kind: TokenKind::Statement,
        holder_id,
        workspace_id,
        org_id,
        workload: None,
        person_id: None,
        statement: Some(StatementClaim {
            statement_id: holder_id,
            principal_id: holder_id,
        }),
    }));
    all.push(InternalCaller::Bootstrap);
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::{Audit, Credential, Method};

    static ENTRY: RouteEntry = RouteEntry::new(
        Method::Get,
        "/internal/v1/test",
        Credential::Public,
        Audit::ReadNotRecorded,
    );

    #[test]
    fn a_check_debugs_as_its_entry_s_path_without_the_proof() {
        let check = Check {
            entry: &ENTRY,
            auth: Arc::new(PeerPrograms::new(Uuid::nil(), BTreeMap::new())),
        };
        assert_eq!(
            format!("{check:?}"),
            r#"Check { entry: "/internal/v1/test", .. }"#
        );
    }
}
