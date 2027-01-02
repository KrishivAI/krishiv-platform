// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `POST /api/v1/w/{ws}/access:explain` ([`grants::EXPLAIN`], X8): the chain that gives a principal a verb on an
//! object, or the links up to the missing one.
//!
//! **Who may ask.** Any member of the workspace (the route table's `use` on it). **About oneself** (no
//! `principal`, or the caller's own id) it is read, not recorded, and an object the caller cannot see is `404`
//! like everywhere else (hidden means absent, rule 5) *(mine, who sees it)*. **About another principal** the
//! caller needs `MANAGE` on the object, decided now (never rule 8's cache); then one `access.explain` record (the
//! caller as principal, the object, the verb as privilege, `principal_id` the one asked about), and the answer,
//! whatever the asked principal can see. Without `MANAGE`: a denied `access.explain` record and `403`, or `404`
//! when the caller cannot see the object.
//!
//! **The body** ([`ExplainRequest`]): `verb` is a wire word of a verb that takes no kind (`USE`, `READ`, `WRITE`,
//! `RUN`, `RUN CODE`, `MANAGE`); `CREATE` is refused (`400` on `verb`) since the body names no kind *(mine)*.
//! `principal` is a person or service principal id of the organization (`400` on `principal` otherwise); a team
//! is refused, since a team holds rights for its members and is never itself the subject of a decision *(mine)*.
//! An id whose prefix does not fit the principal's kind (a team's uuid with a person's prefix) names no principal.
//! **These `400`s come after the `MANAGE` check and are not recorded** *(mine, on purpose, unlike a grant
//! change, which checks its body first)*: answering them first would tell a caller without `MANAGE` which ids are
//! principals of the organization and of what kind.
//!
//! **The answer** ([`Explanation`]): `allowed`; the chain, each link naming the object its grant, role or
//! ownership sits on, the verb held (a link held through `MANAGE` names `MANAGE`) and `held_by` (`direct`, `team`
//! with the team in `through`, `role` with the role in `role` and, when the role is bound to a team, the team in
//! `through`, `owner`, `member`, `organization_admin`, or `missing`); a principal that is not active gets
//! `allowed: false`, no chain and its `state`.

use axum::Extension;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::Recorder;
use krishiv_platform_api::{ApiJson, ApiRouter, Caller, HttpError, MountError};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, RecordTable, write_record,
};
use krishiv_platform_types::{ApiError, ErrorCode, PlatformId, TagId, TeamId};
use uuid::Uuid;

use crate::decide::failure;
use crate::decision::{Decision, How, Link, Node, Outcome, Verb};
use crate::grant_read::Named;
use crate::grant_routes::{
    GrantRoutes, Refusal, grantee_of, parse_object, prefix_fits, principal_party, problem,
    signed_in, workspace_of,
};
use crate::grants::{self, ChainLink, ExplainRequest, Explanation};
use crate::read::decide_many;

impl GrantRoutes {
    /// `POST …/access:explain` (module doc).
    async fn explain(
        &self,
        caller: Caller,
        recorder: &Recorder,
        ws: &str,
        body: ExplainRequest,
    ) -> Result<Response, ApiError> {
        let workspace = workspace_of(ws)?;
        let (kind, _) = parse_object(&body.object)?;
        let verb = verb_of(&body.verb)?;
        let asked = match body.principal.as_deref() {
            Some(p) => grantee_of(p, "principal")?,
            None => caller.principal_id,
        };
        let found = self.resolve(caller.org_id, workspace, &body.object).await?;
        let nodes = Self::nodes(workspace, &body.object, found.as_deref());

        if asked == caller.principal_id {
            let decision = self.decide(caller, workspace, asked, verb, &nodes).await?;
            // A question about oneself is no audited read, so this answer is not marked as a refusal.
            let Some(path) = found.filter(|_| decision.outcome != Outcome::Hidden) else {
                return Err(ApiError::not_found());
            };
            return Ok(answer(&decision, &path));
        }

        let managed = self.manage(caller, workspace, &nodes).await?;
        let Some(path) = found else {
            return Err(self.unseen(&body.object, None, "MANAGE"));
        };
        let wire_id = path.last().map_or("", |named| named.wire.as_str());
        let refusal = Refusal {
            caller,
            recorder,
            workspace,
            entry: &grants::EXPLAIN,
            kind,
            wire_id,
        };
        match managed {
            Outcome::Allowed => {}
            Outcome::Hidden => {
                return Err(self.unseen(&body.object, Some(wire_id), "MANAGE"));
            }
            Outcome::Denied | Outcome::Inactive(_) => {
                self.refused(&refusal, None).await?;
                return Err(ApiError::new(
                    ErrorCode::PermissionDenied,
                    "You do not have the access this needs.",
                )
                .with_hint(
                    "Only someone who manages the object can ask about another principal.",
                ));
            }
        }

        let mut tx = self.begin(caller, workspace).await?;
        let asked_kind: Option<String> =
            sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
                .bind(asked)
                .fetch_optional(&mut *tx)
                .await
                .map_err(|e| failure(&StoreError::from(e)))?;
        let principal_wire = body.principal.as_deref().unwrap_or_default();
        match asked_kind.as_deref() {
            Some(kind) if !prefix_fits(principal_wire, kind) => {
                return Err(ApiError::invalid_fields(
                    "The principal is not one of the organization.",
                    vec![problem("principal", "no such principal")],
                ));
            }
            None => {
                return Err(ApiError::invalid_fields(
                    "The principal is not one of the organization.",
                    vec![problem("principal", "no such principal")],
                ));
            }
            Some("team") => {
                return Err(ApiError::invalid_fields(
                    "A team is not asked about; ask about one of its members.",
                    vec![problem("principal", "a team")],
                ));
            }
            Some(_) => {}
        }
        let asked_wire = principal_party(&mut tx, asked).await?.0;
        let principal = principal_party(&mut tx, caller.principal_id).await?;
        let details = [("principal_id", asked_wire.as_str())];
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Workspace,
            "access.explain",
            RecordOutcome::Allowed,
        );
        record.principal = Some(Party {
            id: &principal.0,
            name: None,
            kind: principal.1,
        });
        record.object = Some(Object {
            kind: kind.word(),
            id: Some(wire_id),
            name: None,
        });
        record.privilege = Some(verb.columns().0);
        record.details = &details;
        recorder.fill(&mut record);
        write_record(&mut tx, &record)
            .await
            .map_err(|e| failure(&e))?;
        tx.commit().await.map_err(|e| failure(&e))?;

        let decision = self.decide(caller, workspace, asked, verb, &nodes).await?;
        Ok(answer(&decision, &path))
    }

    /// `asked`'s decision of `verb` on `nodes`, read now.
    async fn decide(
        &self,
        caller: Caller,
        workspace: Uuid,
        asked: Uuid,
        verb: Verb,
        nodes: &[Node],
    ) -> Result<Decision, ApiError> {
        let mut decided = decide_many(
            self.store(),
            caller.org_id,
            workspace,
            asked,
            verb,
            &[nodes],
        )
        .await
        .map_err(|e| failure(&e))?;
        Ok(decided.pop().unwrap_or(Decision {
            outcome: Outcome::Hidden,
            chain: Vec::new(),
        }))
    }
}

/// A verb of the body: a wire word of a verb with no kind.
fn verb_of(word: &str) -> Result<Verb, ApiError> {
    Verb::from_columns(word, "").ok_or_else(|| {
        ApiError::invalid_fields(
            "The verb is not one this route explains.",
            vec![problem("verb", "USE, READ, WRITE, RUN, RUN CODE or MANAGE")],
        )
    })
}

/// The `200` answer of `decision` over `path`.
fn answer(decision: &Decision, path: &[Named]) -> Response {
    let explanation = Explanation {
        allowed: decision.outcome == Outcome::Allowed,
        chain: chain(decision, path),
        state: match decision.outcome {
            Outcome::Inactive(state) => Some(state.word().to_owned()),
            _ => None,
        },
    };
    (StatusCode::OK, axum::Json(explanation)).into_response()
}

/// `decision`'s chain as the wire names it, over `path` (the nodes it was decided on, with their wire ids): the
/// `chain` of an `access:explain` answer and of a `permission_denied` error's body.
#[must_use]
pub fn chain(decision: &Decision, path: &[Named]) -> Vec<ChainLink> {
    decision
        .chain
        .iter()
        .filter_map(|link| chain_link(link, path))
        .collect()
}

/// One link as the wire names it; `None` for a link outside `path` (never made by the decision).
fn chain_link(link: &Link, path: &[Named]) -> Option<ChainLink> {
    let at = path.get(link.at)?;
    let team = |t: Uuid| Some(TeamId::from_uuid(t).to_string());
    let (held_by, through, role) = match link.how {
        How::Direct => ("direct", None, None),
        How::Team(t) => ("team", team(t), None),
        How::Role(r, holder) => ("role", holder.and_then(team), Some(r.word().to_owned())),
        How::Tag { team: t, .. } => ("tag", t.and_then(team), None),
        How::Owner => ("owner", None, None),
        How::Member => ("member", None, None),
        How::OrganizationAdmin => ("organization_admin", None, None),
        How::Missing => ("missing", None, None),
    };
    Some(ChainLink {
        object: at.object(),
        verb: link.verb.columns().0.to_owned(),
        held_by: held_by.to_owned(),
        through,
        role,
        tag: match link.how {
            How::Tag { tag, .. } => Some(TagId::from_uuid(tag).to_string()),
            _ => None,
        },
        expires_at: link.expires_at.map(|at| at.to_string()),
    })
}

/// Mounts [`grants::EXPLAIN`] on `router`, answered from `routes`. The router needs the access check
/// ([`crate::check::DecisionCheck`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount_explain<S>(
    router: ApiRouter<S>,
    routes: &GrantRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let routes = routes.clone();
    router.mount(
        &grants::EXPLAIN,
        move |caller: Option<Extension<Caller>>,
              recorder: Recorder,
              Path(ws): Path<String>,
              ApiJson(body): ApiJson<ExplainRequest>| async move {
            let caller = signed_in(caller)?;
            routes
                .explain(caller, &recorder, &ws, body)
                .await
                .map_err(HttpError)
        },
    )
}
