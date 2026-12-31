// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET /api/v1/org/overview` ([`org::OVERVIEW`]; `/org`): the organization on one screen for its admins.
//!
//! **Who.** The entry asks for an organization admin; the router's access check decides before the handler runs.
//! A read, so no audit record.
//!
//! **One read.** The counts come from one statement of one organization transaction, so they agree with each
//! other; the lists (workspaces, administrators, providers) are read after it in the same transaction, each with
//! its total and at most 20 rows. The install's health is read after the transaction ended, so a slow part
//! holds no connection; it is absent where the install gives none ([`Install::health`]).
//!
//! **Attention** is computed from the answer's own numbers, so a line never disagrees with the
//! section it points at.

use axum::Extension;
use axum::extract::{FromRef, State};
use krishiv_platform_api::health::HealthState;
use krishiv_platform_api::system_health::SystemHealth;
use krishiv_platform_api::{ApiJson, ApiRouter, HttpError, MountError, RouteEntry};
use krishiv_platform_store::StoreError;
use krishiv_platform_types::{
    PersonId, PlatformId as _, PrincipalKind, PrincipalRef, ServicePrincipalId, TeamId, WorkspaceId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::authn::Signed;
use crate::org::{
    self, Attention, AttentionKind, Edition, Overview, OverviewAdministrators,
    OverviewOrganization, OverviewPeople, OverviewProvider, OverviewSignIn, OverviewSystem,
    OverviewWorkspace, OverviewWorkspaces,
};
use crate::own::{open, signed};
use crate::people::{has_credentials, methods_cte, needs_reset};
use crate::routes::{AuthApi, commit, internal, store_failure};
use crate::sign_in;
use crate::tenancy::WorkspaceState;
use crate::token::CLI_IDLE_DAYS;

/// The most workspaces, administrators and providers the overview names.
const LISTED: i64 = 20;

/// What the overview says of the install, not of the organization.
#[derive(Clone)]
pub struct Install {
    /// The edition.
    pub edition: Edition,
    /// The platform's version.
    pub version: String,
    /// The install's health; `None` where its admins do not run it.
    pub health: Option<SystemHealth>,
}

impl std::fmt::Debug for Install {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Install")
            .field("edition", &self.edition)
            .field("version", &self.version)
            .finish_non_exhaustive()
    }
}

/// The entries this module mounts.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![&org::OVERVIEW]
}

/// Mounts [`entries`]; the router needs an access check that decides the organization admin role and the
/// authentication layer ([`crate::authn`]).
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>, install: Install) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router.mount(
        &org::OVERVIEW,
        move |State(api): State<AuthApi>, caller: Option<Extension<Signed>>| {
            let install = install.clone();
            async move { overview(&api, caller, &install).await }
        },
    )
}

async fn overview(
    api: &AuthApi,
    caller: Option<Extension<Signed>>,
    install: &Install,
) -> Result<ApiJson<Overview>, HttpError> {
    let org_id = signed(caller)?.org_id;
    let mut tx = open(api, org_id).await?;
    let read = read(&mut tx, org_id)
        .await
        .map_err(|e| store_failure(&StoreError::Database(e)))?;
    commit(tx).await?;
    let system = match &install.health {
        Some(health) => Some(OverviewSystem {
            state: health.read(org_id).await.state,
        }),
        None => None,
    };
    let administrators = OverviewAdministrators {
        total: read.administrators_total,
        items: read
            .administrators
            .into_iter()
            .map(|(id, kind, name)| principal(id, &kind, name))
            .collect::<Result<_, _>>()?,
    };
    let attention = attention(&read.people, administrators.total, system.as_ref());
    Ok(ApiJson(Overview {
        organization: OverviewOrganization {
            name: read.name,
            edition: install.edition,
            version: install.version.clone(),
            created_at: read.created_at,
        },
        people: read.people,
        sign_in: read.sign_in,
        workspaces: OverviewWorkspaces {
            total: read.workspaces_total,
            items: read
                .workspaces
                .into_iter()
                .map(|(id, name, state)| workspace(id, name, &state))
                .collect::<Result<_, _>>()?,
        },
        administrators,
        system,
        attention,
    }))
}

/// What the database answers.
struct Read {
    name: String,
    created_at: String,
    people: OverviewPeople,
    sign_in: OverviewSignIn,
    workspaces_total: i64,
    workspaces: Vec<(Uuid, String, String)>,
    administrators_total: i64,
    administrators: Vec<(Uuid, String, String)>,
}

/// The counts, one row per organization (`$1`). An invitation is a pending person's unused one; a token counts
/// while sign-in with it works: its holder is active, it has not ended, and a CLI token was used in the last `$2`
/// days. Only active people's credentials are looked up, and the times are compared with the statement's one clock,
/// so no invitation is in two counts or in none.
const COUNTS: &str = concat!(
    methods_cte!(),
    "SELECT o.name, to_char(o.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at, \
       c.*, i.*, r.needs_reset, t.active_tokens, w.workspaces, a.administrators, \
       d.oidc_providers, e.added_providers \
FROM organizations o \
CROSS JOIN LATERAL ( \
    SELECT count(*) FILTER (WHERE kind = 'person' AND state = 'active') AS active, \
           count(*) FILTER (WHERE kind = 'person' AND state = 'pending') AS invited, \
           count(*) FILTER (WHERE kind = 'person' AND state = 'deactivated') AS deactivated, \
           count(*) FILTER (WHERE kind = 'team') AS teams, \
           count(*) FILTER (WHERE kind = 'service' AND state = 'active') AS service_principals \
    FROM principals WHERE org_id = o.id) c \
CROSS JOIN LATERAL ( \
    SELECT count(*) FILTER (WHERE v.expires_at > statement_timestamp() \
                              AND v.expires_at <= statement_timestamp() + interval '2 days') AS invitations_expiring, \
           count(*) FILTER (WHERE v.expires_at <= statement_timestamp()) AS invitations_expired \
    FROM invitations v JOIN principals p ON p.org_id = v.org_id AND p.id = v.principal_id \
    WHERE v.org_id = o.id AND v.kind = 'invite' AND v.used_at IS NULL AND p.state = 'pending') i \
CROSS JOIN LATERAL ( \
    SELECT count(*) FILTER (WHERE ",
    needs_reset!(),
    ") AS needs_reset FROM principals p ",
    has_credentials!(),
    "WHERE p.org_id = o.id AND p.kind = 'person' AND p.state = 'active') r \
CROSS JOIN LATERAL ( \
    SELECT count(*) AS active_tokens \
    FROM api_tokens k JOIN principals p ON p.org_id = k.org_id AND p.id = k.principal_id \
    WHERE k.org_id = o.id AND p.state = 'active' \
      AND (k.expires_at IS NULL OR k.expires_at > statement_timestamp()) \
      AND (k.kind <> 'cli' \
           OR coalesce(k.last_used_at, k.created_at) > statement_timestamp() - make_interval(days => $2))) t \
CROSS JOIN LATERAL ( \
    SELECT count(*) AS workspaces FROM workspaces WHERE org_id = o.id AND deleted_at IS NULL) w \
CROSS JOIN LATERAL ( \
    SELECT count(*) AS administrators \
    FROM org_role_bindings b JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
    WHERE b.org_id = o.id AND b.role = 'org_admin' AND p.state = 'active') a \
CROSS JOIN LATERAL ( \
    SELECT count(*) AS oidc_providers FROM oidc_providers WHERE org_id = o.id) d \
CROSS JOIN LATERAL ( \
    SELECT count(*) AS added_providers FROM sign_in_providers \
    WHERE org_id = o.id \
      AND method = ANY (string_to_array(current_setting('krishiv.sign_in_methods', true), ','))) e \
WHERE o.id = $1"
);

/// The row of [`COUNTS`].
#[derive(sqlx::FromRow)]
struct Counts {
    name: String,
    created_at: String,
    active: i64,
    invited: i64,
    deactivated: i64,
    teams: i64,
    service_principals: i64,
    invitations_expiring: i64,
    invitations_expired: i64,
    needs_reset: i64,
    active_tokens: i64,
    workspaces: i64,
    administrators: i64,
    oidc_providers: i64,
    added_providers: i64,
}

async fn read(conn: &mut PgConnection, org_id: Uuid) -> Result<Read, sqlx::Error> {
    let counts: Counts = sqlx::query_as(COUNTS)
        .bind(org_id)
        .bind(CLI_IDLE_DAYS)
        .fetch_one(&mut *conn)
        .await?;
    let methods = sign_in::methods(conn, org_id).await?;
    let providers: Vec<(String, bool)> = sqlx::query_as(
        "SELECT name, enabled FROM oidc_providers WHERE org_id = $1 ORDER BY lower(name), id LIMIT $2",
    )
    .bind(org_id)
    .bind(LISTED)
    .fetch_all(&mut *conn)
    .await?;
    let added: Vec<(String, bool)> = sqlx::query_as(
        "SELECT name, enabled FROM sign_in_providers WHERE org_id = $1 \
         AND method = ANY (string_to_array(current_setting('krishiv.sign_in_methods', true), ',')) \
         ORDER BY lower(name), id LIMIT $2",
    )
    .bind(org_id)
    .bind(LISTED)
    .fetch_all(&mut *conn)
    .await?;
    let workspaces: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT id, name, state FROM workspaces WHERE org_id = $1 AND deleted_at IS NULL \
         ORDER BY name COLLATE \"C\", id LIMIT $2",
    )
    .bind(org_id)
    .bind(LISTED)
    .fetch_all(&mut *conn)
    .await?;
    let administrators = sqlx::query_as(
        "SELECT p.id, p.kind, p.name FROM org_role_bindings b \
         JOIN principals p ON p.org_id = b.org_id AND p.id = b.principal_id \
         WHERE b.org_id = $1 AND b.role = 'org_admin' AND p.state = 'active' \
         ORDER BY p.name_key, p.id LIMIT $2",
    )
    .bind(org_id)
    .bind(LISTED)
    .fetch_all(&mut *conn)
    .await?;
    Ok(Read {
        name: counts.name,
        created_at: counts.created_at,
        people: OverviewPeople {
            active: counts.active,
            invited: counts.invited,
            invitations_expiring: counts.invitations_expiring,
            invitations_expired: counts.invitations_expired,
            deactivated: counts.deactivated,
            needs_reset: counts.needs_reset,
            teams: counts.teams,
            service_principals: counts.service_principals,
            active_tokens: counts.active_tokens,
        },
        sign_in: OverviewSignIn {
            methods,
            oidc_providers_total: counts.oidc_providers,
            oidc_providers: providers.into_iter().map(provider).collect(),
            providers_total: counts.added_providers,
            providers: added.into_iter().map(provider).collect(),
        },
        workspaces_total: counts.workspaces,
        workspaces,
        administrators_total: counts.administrators,
        administrators,
    })
}

/// An identity provider on the wire.
fn provider((name, enabled): (String, bool)) -> OverviewProvider {
    OverviewProvider { name, enabled }
}

/// A workspace on the wire.
fn workspace(id: Uuid, name: String, state: &str) -> Result<OverviewWorkspace, HttpError> {
    let state = match state {
        "creating" => WorkspaceState::Creating,
        "active" => WorkspaceState::Active,
        "deleting" => WorkspaceState::Deleted,
        _ => return Err(internal("a workspace state the overview does not know")),
    };
    Ok(OverviewWorkspace {
        id: WorkspaceId::from_uuid(id),
        name,
        state,
    })
}

/// A principal on the wire; an agent's id has the service principals' prefix, its kind its own.
fn principal(id: Uuid, kind: &str, name: String) -> Result<PrincipalRef, HttpError> {
    let (kind, id) = match kind {
        "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
        "team" => (PrincipalKind::Team, TeamId::from_uuid(id).to_string()),
        "service" => (
            PrincipalKind::ServicePrincipal,
            ServicePrincipalId::from_uuid(id).to_string(),
        ),
        "agent" => (
            PrincipalKind::Agent,
            ServicePrincipalId::from_uuid(id).to_string(),
        ),
        _ => return Err(internal("a principal kind the overview does not know")),
    };
    Ok(PrincipalRef {
        kind,
        id,
        name: Some(name),
    })
}

/// What needs attention, the most urgent first: at most one line a kind, so at most five. A health that could not
/// be read (`unavailable`) is a line too: the admin cannot tell whether the install works.
fn attention(
    people: &OverviewPeople,
    administrators: i64,
    system: Option<&OverviewSystem>,
) -> Vec<Attention> {
    let counted = |kind, count: i64| {
        (count > 0).then_some(Attention {
            kind,
            count: Some(count),
        })
    };
    let plain = |kind, holds: bool| holds.then_some(Attention { kind, count: None });
    [
        plain(
            AttentionKind::System,
            system.is_some_and(|s| s.state != HealthState::Ok),
        ),
        plain(AttentionKind::SingleAdministrator, administrators == 1),
        counted(AttentionKind::NeedsReset, people.needs_reset),
        counted(
            AttentionKind::InvitationsExpired,
            people.invitations_expired,
        ),
        counted(
            AttentionKind::InvitationsExpiring,
            people.invitations_expiring,
        ),
    ]
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOBODY: OverviewPeople = OverviewPeople {
        active: 2,
        invited: 0,
        invitations_expiring: 0,
        invitations_expired: 0,
        deactivated: 0,
        needs_reset: 0,
        teams: 0,
        service_principals: 0,
        active_tokens: 0,
    };

    fn kinds(lines: &[Attention]) -> Vec<(AttentionKind, Option<i64>)> {
        lines.iter().map(|l| (l.kind, l.count)).collect()
    }

    #[test]
    fn nothing_needs_attention_in_a_healthy_organization() {
        let ok = OverviewSystem {
            state: HealthState::Ok,
        };
        assert_eq!(attention(&NOBODY, 2, Some(&ok)), []);
        assert_eq!(attention(&NOBODY, 2, None), []);
    }

    #[test]
    fn the_lines_come_most_urgent_first() {
        let people = OverviewPeople {
            invitations_expiring: 1,
            invitations_expired: 2,
            needs_reset: 3,
            ..NOBODY
        };
        for state in [HealthState::Attention, HealthState::Unavailable] {
            assert_eq!(
                kinds(&attention(&people, 1, Some(&OverviewSystem { state }))),
                [
                    (AttentionKind::System, None),
                    (AttentionKind::SingleAdministrator, None),
                    (AttentionKind::NeedsReset, Some(3)),
                    (AttentionKind::InvitationsExpired, Some(2)),
                    (AttentionKind::InvitationsExpiring, Some(1)),
                ]
            );
        }
    }
}
