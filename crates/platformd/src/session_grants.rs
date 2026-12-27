// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The grant of an open session (`ai-gateway.md` section 4.0): a compute's member opens it with
//! [`ACCESS_CHECK`](crate::access_check::ACCESS_CHECK) (`grant: true`), renews it with [`RENEW_GRANT`] and ends it
//! with [`CLOSE_GRANT`]. The routes are on the compute-internal listener, for the member's own compute only.
//!
//! **A grant** is 256 random bits, live for [`LIFETIME_SECONDS`] from its open or its last renewal. Only its SHA-256
//! is kept, in one row a session (`session_grants`): the id is in the answer to the member and nowhere else, not in a
//! log line, a record or an error. The row binds it to the member, the session id, the principal, the `actor`,
//! `delegated_by` and `acting_app` ([`Bound`]), each compared whole.
//!
//! **What it is for:** the member exchanges it for a token of the AI gateway (`crate::gateway_token`).
//!
//! **Opening again** with the same binding replaces the grant at once. A session id bound to someone else is `409`,
//! until [`SESSION_GRANT_KEPT`] has passed since its last renewal.
//!
//! **A renewal** decides again: the principal's state, then, for a session with an `actor`, that the person is still
//! signed in to that client with MCP on ([`is_signed_in`]), then `RUN`, then the grant. A refusal for the state or for
//! `RUN` is counted and recorded, as a refused `RUN` is at an open. It keeps the id, so it can be repeated. A refused
//! renewal changes nothing: the compute closes the session. After [`SESSION_GRANT_KEPT`] without one the grant is
//! unknown, whether or not its row is swept yet.
//!
//! **A close** ends the session's grant whichever id it names, and is `204` for a session nobody knows.
//!
//! An open of a session that has no live grant, and its end, are each a `session.changed` event in the same
//! transaction ([`session_grants`]); a renewal, or a new grant for an open session, is none.

use axum::Extension;
use axum::extract::State;
use axum::http::StatusCode;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::internal::{CallerKind, InternalCaller, Object, TokenCaller};
use krishiv_platform_api::openapi::{Answer, Doc, schema};
use krishiv_platform_api::{ApiJson, Audit, HttpError, Listener, Method, RouteEntry};
use krishiv_platform_computes::statement_api::{RUN_ACTION, RunDecision};
use krishiv_platform_store::queue::housekeeping::SESSION_GRANT_KEPT;
use krishiv_platform_store::session_grants::{self, Ended};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, Secret};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::access_check::{
    AccessAnswer, AccessPrincipal, AccessReason, BODY_LIMIT, SessionAccess, is_signed_in, member_of,
};
use crate::act_as::principal_uuid;
use crate::statement_access::{SessionAsked, commit, failure};

/// How long a grant lives after its open or its last renewal.
pub(crate) const LIFETIME_SECONDS: u32 = 600;
/// The longest `actor`, `delegated_by` and `acting_app`.
const NAME_LIMIT: usize = 2048;
/// The row of the session `$3`, `$4` of the workspace `$1`, `$2` with the binding `$5` to `$8`, still renewable:
/// not closed, and renewed less than `$9` seconds ago.
macro_rules! live_row {
    () => {
        "org_id = $1 AND workspace_id = $2 AND member_id = $3 AND session_id = $4 AND principal_id = $5 \
         AND actor IS NOT DISTINCT FROM $6 AND delegated_by IS NOT DISTINCT FROM $7 \
         AND acting_app IS NOT DISTINCT FROM $8 AND closed_at IS NULL \
         AND renewed_at > now() - make_interval(secs => $9)"
    };
}

static RENEW_ANSWERS: &[Answer] = &[Answer::json(
    200,
    "Whether the session may stay open, with its grant; when not, why.",
    schema::<AccessAnswer>,
)];

/// `POST /internal/compute/v1/session-grants:renew`.
pub(crate) static RENEW_GRANT: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/session-grants:renew",
    Listener::ComputeInternal,
    &[CallerKind::Compute { workload: None }],
    Object::Itself,
    Audit::Action(RUN_ACTION),
)
.records_own_denials()
.body_limit(BODY_LIMIT)
.phase(1)
.doc(Doc {
    operation_id: "renew_session_grant",
    summary: "Renew the grant of a session open on the calling compute.",
    request: Some(schema::<RenewRequest>),
    answers: RENEW_ANSWERS,
});

/// `POST /internal/compute/v1/session-grants:close`.
pub(crate) static CLOSE_GRANT: RouteEntry = RouteEntry::internal(
    Method::Post,
    "/internal/compute/v1/session-grants:close",
    Listener::ComputeInternal,
    &[CallerKind::Compute { workload: None }],
    Object::Itself,
    Audit::ReadNotRecorded,
)
.body_limit(BODY_LIMIT)
.phase(1)
.doc(Doc {
    operation_id: "close_session_grant",
    summary: "End the grant of a session of the calling compute.",
    request: Some(schema::<CloseRequest>),
    answers: &[Answer::empty(
        204,
        "The session has no grant; also when it never had one.",
    )],
});

/// A grant, as its member gets it.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct SessionGrant {
    /// The grant's id: 43 characters. It proves the session, so it is never logged.
    pub id: Secret,
    /// How long it lives from this answer.
    pub lifetime_seconds: u32,
}

impl SessionGrant {
    const fn of(id: Secret) -> Self {
        Self {
            id,
            lifetime_seconds: LIFETIME_SECONDS,
        }
    }
}

/// The principal a session runs as.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantSubject {
    /// The principal's id.
    pub name: String,
}

/// One session's renewal. `delegated_by`, `actor` and `acting_app` are as they were at the open.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RenewRequest {
    /// The calling compute: `<workspace>/<compute>`.
    pub compute_id: String,
    /// The session.
    pub session_id: String,
    /// The grant to renew.
    pub grant_id: Secret,
    /// Who the session runs as.
    pub subject: GrantSubject,
    /// The certificate's name that acted for the subject.
    #[serde(default)]
    pub delegated_by: Option<String>,
    /// The OAuth client acting for the subject.
    #[serde(default)]
    pub actor: Option<String>,
    /// The app the session was opened for.
    #[serde(default)]
    pub acting_app: Option<String>,
}

/// One session's end.
#[derive(Debug, Clone, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CloseRequest {
    /// The calling compute: `<workspace>/<compute>`.
    pub compute_id: String,
    /// The session.
    pub session_id: String,
    /// The grant the compute holds, if any; the session's grant ends whichever it is.
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "part of the request; a close needs only the session"
    )]
    pub grant_id: Option<Secret>,
}

/// Whom a request names, as the store knows them.
pub(crate) enum Named {
    /// An active principal.
    Active(Uuid),
    /// A principal known here that is deactivated or deleted.
    Ended(Uuid),
    /// Nobody known here.
    Unknown,
}

/// The session of a request, and what its grant is bound to besides the principal.
#[derive(Clone, Copy)]
pub(crate) struct Bound<'a> {
    member: &'a TokenCaller,
    session_id: &'a str,
    actor: Option<&'a str>,
    delegated_by: Option<&'a str>,
    acting_app: Option<&'a str>,
}

impl<'a> Bound<'a> {
    /// The session `session_id` of `member`; `400` for an id or a name that no grant can be bound to.
    pub(crate) fn new(
        member: &'a TokenCaller,
        session_id: &'a str,
        actor: Option<&'a str>,
        delegated_by: Option<&'a str>,
        acting_app: Option<&'a str>,
    ) -> Result<Self, ApiError> {
        if !is_session_id(session_id) {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "`session_id` is 22 to 64 visible ASCII characters.",
            ));
        }
        let fits =
            |name: &str| (1..=NAME_LIMIT).contains(&name.len()) && !name.contains(char::is_control);
        if ![actor, delegated_by, acting_app]
            .into_iter()
            .flatten()
            .all(fits)
        {
            return Err(ApiError::new(
                ErrorCode::InvalidRequest,
                "`actor`, `delegated_by` and `acting_app` are 1 to 2048 bytes without control characters.",
            ));
        }
        Ok(Self {
            member,
            session_id,
            actor,
            delegated_by,
            acting_app,
        })
    }

    /// `answer` about `principal`, naming what the request sent, so the compute can compare it.
    pub(crate) fn answer(&self, answer: AccessAnswer, principal: Option<Uuid>) -> AccessAnswer {
        AccessAnswer {
            principal: principal.map(|id| AccessPrincipal::of(self.member.org_id, id)),
            actor: self.actor.map(ToOwned::to_owned),
            delegated_by: self.delegated_by.map(ToOwned::to_owned),
            acting_app: self.acting_app.map(ToOwned::to_owned),
            ..answer
        }
    }

    /// The principal `name`. A deleted one is known by the session's own row.
    pub(crate) async fn named(&self, tx: &mut TenantTx, name: &str) -> Result<Named, ApiError> {
        let Some(id) = principal_uuid(name) else {
            return Ok(Named::Unknown);
        };
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM principals WHERE org_id = $1 AND id = $2")
                .bind(self.member.org_id)
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(database)?;
        Ok(match state.as_deref() {
            Some("active") => Named::Active(id),
            Some("deactivated") => Named::Ended(id),
            Some(_) => Named::Unknown,
            None if self.was_opened_by(tx, id).await? => Named::Ended(id),
            None => Named::Unknown,
        })
    }

    /// Whether `principal` opened this session and is no member of the workspace any more, itself or by a team.
    pub(crate) async fn has_left(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
    ) -> Result<bool, ApiError> {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM workspace_members m WHERE m.org_id = $1 AND m.workspace_id = $2 \
             AND (m.principal_id = $3 OR EXISTS (SELECT 1 FROM team_members t WHERE t.org_id = m.org_id \
             AND t.team_id = m.principal_id AND t.principal_id = $3)))",
        )
        .bind(self.member.org_id)
        .bind(self.member.workspace_id)
        .bind(principal)
        .fetch_one(&mut **tx)
        .await
        .map_err(database)?;
        Ok(!member && self.was_opened_by(tx, principal).await?)
    }

    async fn was_opened_by(&self, tx: &mut TenantTx, principal: Uuid) -> Result<bool, ApiError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM session_grants WHERE org_id = $1 AND workspace_id = $2 \
             AND member_id = $3 AND session_id = $4 AND principal_id = $5)",
        )
        .bind(self.member.org_id)
        .bind(self.member.workspace_id)
        .bind(self.member.holder_id)
        .bind(self.session_id)
        .bind(principal)
        .fetch_one(&mut **tx)
        .await
        .map_err(database)
    }

    /// Whether the session has a grant that could still be renewed for `principal`.
    pub(crate) async fn is_known(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
    ) -> Result<bool, ApiError> {
        sqlx::query_scalar(concat!(
            "SELECT EXISTS (SELECT 1 FROM session_grants WHERE ",
            live_row!(),
            ")"
        ))
        .bind(self.member.org_id)
        .bind(self.member.workspace_id)
        .bind(self.member.holder_id)
        .bind(self.session_id)
        .bind(principal)
        .bind(self.actor)
        .bind(self.delegated_by)
        .bind(self.acting_app)
        .bind(SESSION_GRANT_KEPT.as_secs_f64())
        .fetch_one(&mut **tx)
        .await
        .map_err(database)
    }

    /// Gives the session a new grant for `principal`, in place of the one it has. `known`: the request was allowed
    /// because the session's grant was known, so it must still be. `409` when the session is someone else's.
    pub(crate) async fn open(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
        known: bool,
    ) -> Result<SessionGrant, ApiError> {
        let id = new_grant_id()?;
        let session = (
            self.member.org_id,
            self.member.workspace_id,
            self.member.holder_id,
        );
        let kept = SESSION_GRANT_KEPT.as_secs_f64();
        session_grants::remove_expired(tx, session, self.session_id, kept)
            .await
            .map_err(|e| failure(&e))?;
        let sql = if known {
            concat!(
                "UPDATE session_grants SET id_sha256 = $10, renewed_at = now() WHERE ",
                live_row!()
            )
        } else {
            "INSERT INTO session_grants AS g (org_id, workspace_id, member_id, session_id, principal_id, actor, \
             delegated_by, acting_app, id_sha256) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $10) \
             ON CONFLICT (org_id, workspace_id, member_id, session_id) DO UPDATE SET \
             id_sha256 = EXCLUDED.id_sha256, renewed_at = now(), closed_at = NULL, \
             opened_at = CASE WHEN g.closed_at IS NULL THEN g.opened_at ELSE now() END, \
             version = g.version + CASE WHEN g.closed_at IS NULL THEN 0 ELSE 1 END \
             WHERE g.renewed_at > now() - make_interval(secs => $9) AND g.principal_id = EXCLUDED.principal_id \
             AND g.actor IS NOT DISTINCT FROM EXCLUDED.actor \
             AND g.delegated_by IS NOT DISTINCT FROM EXCLUDED.delegated_by \
             AND g.acting_app IS NOT DISTINCT FROM EXCLUDED.acting_app"
        };
        if self.write(tx, sql, principal, &id).await? {
            session_grants::say_opened(tx, session, self.session_id)
                .await
                .map_err(|e| failure(&e))?;
            Ok(SessionGrant::of(id))
        } else {
            Err(ApiError::new(
                ErrorCode::Conflict,
                "This session id belongs to another session.",
            ))
        }
    }

    /// Restarts the lifetime of the session's grant `id`; `None` when that is not its grant.
    async fn renew(
        &self,
        tx: &mut TenantTx,
        principal: Uuid,
        id: &Secret,
    ) -> Result<Option<SessionGrant>, ApiError> {
        let sql = concat!(
            "UPDATE session_grants SET renewed_at = now() WHERE ",
            live_row!(),
            " AND id_sha256 = $10"
        );
        let renewed = self.write(tx, sql, principal, id).await?;
        Ok(renewed.then(|| SessionGrant::of(id.clone())))
    }

    /// Runs `sql` over the binding (`$1` to `$8`), the time a grant is kept (`$9`) and the hash of `id` (`$10`);
    /// whether it wrote the row.
    async fn write(
        &self,
        tx: &mut TenantTx,
        sql: &'static str,
        principal: Uuid,
        id: &Secret,
    ) -> Result<bool, ApiError> {
        let written = sqlx::query(sql)
            .bind(self.member.org_id)
            .bind(self.member.workspace_id)
            .bind(self.member.holder_id)
            .bind(self.session_id)
            .bind(principal)
            .bind(self.actor)
            .bind(self.delegated_by)
            .bind(self.acting_app)
            .bind(SESSION_GRANT_KEPT.as_secs_f64())
            .bind(Sha256::digest(id.expose()).to_vec())
            .execute(&mut **tx)
            .await
            .map_err(database)?;
        Ok(written.rows_affected() > 0)
    }
}

impl SessionAccess {
    async fn renew(
        &self,
        caller: &InternalCaller,
        recorder: &Recorder,
        request: &RenewRequest,
    ) -> Result<AccessAnswer, ApiError> {
        let member = member_of(caller)?;
        let bound = Bound::new(
            member,
            &request.session_id,
            request.actor.as_deref(),
            request.delegated_by.as_deref(),
            request.acting_app.as_deref(),
        )?;
        let (mut tx, compute) = self.begin(member, &request.compute_id).await?;
        let refused =
            |reason, principal| Ok(bound.answer(AccessAnswer::refused(reason), principal));
        // What a refusal's record names: a renewal carries no token.
        let asked = SessionAsked {
            token_id: None,
            session_id: &request.session_id,
            program_sha256: None,
        };
        let principal = match bound.named(&mut tx, &request.subject.name).await? {
            Named::Active(id) => id,
            Named::Ended(id) => {
                // Nobody inactive holds `RUN`: this writes the refusal's record.
                self.decide(&mut tx, id, recorder, Some(&asked), member, compute)
                    .await?;
                commit(tx, true).await?;
                return refused(AccessReason::Deactivated, Some(id));
            }
            Named::Unknown => return refused(AccessReason::UnknownSubject, None),
        };
        // Only a session of kind `program` has an actor.
        if let Some(actor) = &request.actor
            && !is_signed_in(&mut tx, member, principal, actor).await?
        {
            let reason = AccessReason::TokenNotLive;
            self.decisions
                .record_refused(
                    &mut tx,
                    principal,
                    recorder,
                    Some(&asked),
                    reason.as_str(),
                    compute,
                )
                .await?;
            commit(tx, true).await?;
            return refused(reason, Some(principal));
        }
        let decision = self
            .decide(&mut tx, principal, recorder, Some(&asked), member, compute)
            .await?;
        if !matches!(decision, RunDecision::Allowed { .. }) {
            let left = matches!(decision, RunDecision::Hidden)
                && bound.has_left(&mut tx, principal).await?;
            commit(tx, true).await?;
            return refused(AccessReason::no_run(left), Some(principal));
        }
        let grant = bound.renew(&mut tx, principal, &request.grant_id).await?;
        commit(tx, false).await?;
        if grant.is_none() {
            return refused(AccessReason::UnknownGrant, Some(principal));
        }
        let answer = AccessAnswer {
            grant,
            ..AccessAnswer::allowed()
        };
        Ok(bound.answer(answer, Some(principal)))
    }

    async fn close(&self, caller: &InternalCaller, request: &CloseRequest) -> Result<(), ApiError> {
        let member = member_of(caller)?;
        let (mut tx, _) = self.begin(member, &request.compute_id).await?;
        // No grant has another kind of session id.
        if !is_session_id(&request.session_id) {
            return Ok(());
        }
        session_grants::close(
            &mut tx,
            (member.org_id, member.workspace_id, member.holder_id),
            &request.session_id,
            Ended::Client,
        )
        .await
        .map_err(|e| failure(&e))?;
        commit(tx, false).await
    }
}

/// The handler of [`RENEW_GRANT`].
pub(crate) async fn renew_grant(
    State(state): State<SessionAccess>,
    Extension(caller): Extension<InternalCaller>,
    recorder: Recorder,
    ApiJson(request): ApiJson<RenewRequest>,
) -> Result<ApiJson<AccessAnswer>, HttpError> {
    let answer = state
        .renew(&caller, &recorder, &request)
        .await
        .map_err(HttpError)?;
    state.count_refusal(&answer);
    Ok(ApiJson(answer))
}

/// The handler of [`CLOSE_GRANT`].
pub(crate) async fn close_grant(
    State(state): State<SessionAccess>,
    Extension(caller): Extension<InternalCaller>,
    ApiJson(request): ApiJson<CloseRequest>,
) -> Result<StatusCode, HttpError> {
    state
        .close(&caller, &request)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(HttpError)
}

/// Whether a session id is one the server of a compute makes: 22 to 64 visible ASCII characters.
fn is_session_id(id: &str) -> bool {
    (22..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_graphic())
}

fn new_grant_id() -> Result<Secret, ApiError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| {
        ApiError::new(
            ErrorCode::Unavailable,
            "The access check is not available right now; try again.",
        )
        .with_cause(Cause::new("the system gave no random bytes for a grant"))
    })?;
    Ok(Secret::new(URL_SAFE_NO_PAD.encode(bytes)))
}

fn database(e: sqlx::Error) -> ApiError {
    failure(&StoreError::Database(e))
}

#[cfg(test)]
mod tests {
    use super::{is_session_id, new_grant_id};

    #[test]
    fn a_session_id_is_22_to_64_visible_ascii_characters() {
        for (id, taken) in [
            ("a".repeat(21), false),
            ("a".repeat(22), true),
            ("~".repeat(64), true),
            ("a".repeat(65), false),
            (format!("{} ", "a".repeat(22)), false),
            ("é".repeat(22), false),
        ] {
            assert_eq!(is_session_id(&id), taken, "{id}");
        }
    }

    #[test]
    fn a_grant_id_is_43_url_safe_characters_and_never_the_same() -> Result<(), String> {
        let make = || new_grant_id().map_err(|e| format!("{e:?}"));
        let (one, two) = (make()?, make()?);
        assert_eq!(one.expose().len(), 43);
        assert!(
            one.expose()
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        assert_ne!(one.expose(), two.expose());
        assert!(!format!("{one:?}").contains(one.expose()));
        Ok(())
    }
}
