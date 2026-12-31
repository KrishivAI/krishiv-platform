// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! People and teams that a directory outside the platform manages (`directory_links`): what a plug-in calls to add,
//! change and end them ([`Directory`]), and the guard that keeps the platform's own routes off what a directory would
//! overwrite ([`MANAGED_BY_DIRECTORY`]).
//!
//! **A link** says which plug-in manages a person or a team and what the directory calls them (`external_id`). A
//! principal has one link at most. It counts only while the running program has that plug-in
//! ([`Store::with_directory_sources`]): without it the person or team is the admins' again, and another plug-in may
//! replace the link.
//!
//! **What a directory may change.** [`Directory`] changes only what is linked to its own plug-in; everything else is
//! [`Refused::NotLinked`]. A person or team who is there already gets a link only by [`Directory::link_person`] or
//! [`Directory::link_team`], never because an address or a name is the same. The rules of the admins' routes hold here
//! too: one live person per address, a last admin who stays, an admin who keeps a way to sign in.
//!
//! **What stays open to the admins** for a linked person: the deactivation, a new invitation, the resets, the end of
//! their sessions, and every role and workspace. Refused with `409` [`MANAGED_BY_DIRECTORY`] are a new name (the
//! person's own too), the reactivation, and a linked team's name, members and deletion.
//!
//! **Transactions and records.** Each function works in the caller's transaction and writes the audit record of the
//! admins' action for the same change (`person.add`, `team.member_add`, ...), with the plug-in's name as the detail
//! `source`; what changed nothing has no record. After a refusal the caller rolls back: a refusal found by a constraint
//! has ended the transaction already, and [`Directory::add_person`] may have added the person before it.
//!
//! **Locks.** The principal's row is held before its link is read, so a link and a change of the same principal wait
//! for each other. The link is read in a statement of its own, which sees what committed during the wait. A function
//! that also needs the admin bindings takes them first, as [`crate::person`] does. So a transaction that makes several
//! changes calls [`Directory::deactivate_person`] and [`Directory::reactivate_person`] before the others, or each in a
//! transaction of its own; otherwise it can deadlock with an admin's change.

use krishiv_platform_api::audited::{Changed, Recorder};
use krishiv_platform_api::{Caller, HttpError, IfMatch, RouteEntry};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{Store, StoreError, TenantTx, ways_in};
use krishiv_platform_types::names::{email_key, name_key};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId as _, ServicePrincipalId, TeamId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::org::{self, Member, Named, NewPerson, Person, PersonPatch, Team};
use crate::routes::store_failure;
use crate::{agent, people_routes, person, team, team_routes};

/// The class of `409` when a directory manages the person or the team, so the change is made there.
pub const MANAGED_BY_DIRECTORY: &str = "KRISHIV_MANAGED_BY_DIRECTORY";

/// The class of `409` when a person or team has a link already, or another one has the external id.
pub const DIRECTORY_LINK_TAKEN: &str = "KRISHIV_DIRECTORY_LINK_TAKEN";

/// The longest external id, in bytes; the table's check says the same.
pub const MAX_EXTERNAL_ID_BYTES: usize = 1024;

/// The constraint of one principal per external id.
const EXTERNAL_ID_KEY: &str = "directory_links_external_id";

/// Why a directory's change was not made. The caller rolls back (the module doc).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// No person or team of that id is linked to this directory (`404`).
    #[error("not linked to this directory")]
    NotLinked,
    /// The person or team has a link already (`409`).
    #[error("linked to a directory already")]
    Linked,
    /// Another person, or another team, has the external id (`409`).
    #[error("the external id is another's")]
    ExternalIdTaken,
    /// The external id is empty, too long or has a control character (`400`).
    #[error("not an external id")]
    ExternalId,
    /// The caller would deactivate itself (`400`).
    #[error("the caller is the person to deactivate")]
    Yourself,
    /// A rule for people.
    #[error(transparent)]
    Person(#[from] person::Refused),
    /// A rule for teams.
    #[error(transparent)]
    Team(#[from] team::Refused),
}

impl From<Refused> for HttpError {
    fn from(refused: Refused) -> Self {
        Self(match refused {
            Refused::NotLinked => ApiError::not_found(),
            Refused::Linked => ApiError::new(
                ErrorCode::Conflict,
                "A directory manages this person or team already.",
            )
            .with_class(DIRECTORY_LINK_TAKEN, None),
            Refused::ExternalIdTaken => ApiError::new(
                ErrorCode::Conflict,
                "Another person or team has this external id.",
            )
            .with_class(DIRECTORY_LINK_TAKEN, None),
            Refused::ExternalId => {
                let problem = format!(
                    "The external id must be 1 to {MAX_EXTERNAL_ID_BYTES} bytes, with no control characters."
                );
                ApiError::invalid_fields(
                    problem.clone(),
                    vec![FieldProblem {
                        field: "external_id".to_owned(),
                        problem,
                    }],
                )
            }
            Refused::Yourself => return people_routes::yourself(),
            Refused::Person(refused) => return people_routes::refusal(refused),
            Refused::Team(refused) => return team_routes::refusal(refused),
        })
    }
}

/// What a change answers: the outer error is a failure (`503`, `500`), the inner one a refusal. Both become the
/// request's answer, so a handler may write `??`.
pub type Answered<T> = Result<Result<T, Refused>, HttpError>;

/// Gives the refusal of an inner result to the caller of the function.
macro_rules! allowed {
    ($made:expr) => {
        match $made {
            Ok(made) => made,
            Err(refused) => return Ok(Err(refused.into())),
        }
    };
}

/// Who changes something, for its record. The organization is the caller's.
#[derive(Debug, Clone, Copy)]
pub struct By<'a> {
    /// The request's recorder.
    pub recorder: &'a Recorder,
    /// Who the change is made as.
    pub caller: Caller,
}

/// The kinds of principals a directory manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A person.
    Person,
    /// A team.
    Team,
}

impl Kind {
    /// `principals.kind` and `directory_links.kind`, and an audit object's kind.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Team => "team",
        }
    }
}

/// How a principal's row is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hold {
    /// `FOR NO KEY UPDATE`: for a change of the row.
    Change,
    /// `FOR UPDATE`: for its deletion, from the start, as a stronger lock taken later could deadlock.
    Delete,
}

/// Holds the row of the principal `id` of `kind` until the transaction ends; `false` when there is none.
async fn hold(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    kind: Kind,
    how: Hold,
) -> Result<bool, sqlx::Error> {
    let statement = match how {
        Hold::Change => {
            "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND kind = $3 FOR NO KEY UPDATE"
        }
        Hold::Delete => {
            "SELECT id FROM principals WHERE org_id = $1 AND id = $2 AND kind = $3 FOR UPDATE"
        }
    };
    let found: Option<Uuid> = sqlx::query_scalar(statement)
        .bind(org_id)
        .bind(id)
        .bind(kind.as_str())
        .fetch_optional(conn)
        .await?;
    Ok(found.is_some())
}

/// Refuses a change of what a directory manages: `409` [`MANAGED_BY_DIRECTORY`] when `id` is linked to one of
/// `sources`, the plug-ins of this program. The caller holds the principal's row.
pub(crate) async fn unmanaged(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    kind: Kind,
    sources: &[String],
) -> Result<(), HttpError> {
    if sources.is_empty() {
        return Ok(());
    }
    let source: Option<String> = sqlx::query_scalar(
        "SELECT source FROM directory_links \
         WHERE org_id = $1 AND principal_id = $2 AND kind = $3 AND source = ANY($4)",
    )
    .bind(org_id)
    .bind(id)
    .bind(kind.as_str())
    .bind(sources)
    .fetch_optional(conn)
    .await
    .map_err(db)?;
    let Some(source) = source else {
        return Ok(());
    };
    let what = kind.as_str();
    Err(HttpError(
        ApiError::new(
            ErrorCode::Conflict,
            format!("A directory manages this {what} (`{source}`)."),
        )
        .with_class(MANAGED_BY_DIRECTORY, None)
        .with_hint(format!("Change the {what} in the directory.")),
    ))
}

/// Holds the principal's row, then [`unmanaged`]. An unknown principal passes, for the change itself to refuse.
pub(crate) async fn hold_unmanaged(
    conn: &mut PgConnection,
    org_id: Uuid,
    id: Uuid,
    kind: Kind,
    how: Hold,
    sources: &[String],
) -> Result<(), HttpError> {
    if sources.is_empty() || !hold(conn, org_id, id, kind, how).await.map_err(db)? {
        return Ok(());
    }
    unmanaged(conn, org_id, id, kind, sources).await
}

/// A database failure as its answer.
fn db(error: sqlx::Error) -> HttpError {
    store_failure(&StoreError::from(error))
}

/// Whether the text can be an external id.
fn valid(external_id: &str) -> Result<(), Refused> {
    if external_id.is_empty()
        || external_id.len() > MAX_EXTERNAL_ID_BYTES
        || external_id.chars().any(char::is_control)
    {
        return Err(Refused::ExternalId);
    }
    Ok(())
}

/// The people and teams of one plug-in's directory.
#[derive(Debug, Clone)]
pub struct Directory {
    /// The plug-in's name.
    source: String,
    /// The names of all the program's plug-ins.
    sources: Vec<String>,
}

impl Directory {
    /// The directory of the plug-in `source`, one that `store` was told of.
    ///
    /// # Errors
    /// [`StoreError::Refused`] for a name that is not in [`Store::directory_sources`]: its links would have no effect.
    pub fn new(store: &Store, source: &str) -> Result<Self, StoreError> {
        let sources = store.directory_sources();
        if !sources.iter().any(|s| s == source) {
            return Err(StoreError::Refused(format!(
                "`{source}` is no plug-in of this program"
            )));
        }
        Ok(Self {
            source: source.to_owned(),
            sources: sources.to_vec(),
        })
    }

    /// The person with this external id; `None` when no person has it.
    ///
    /// # Errors
    /// The database.
    pub async fn person(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        external_id: &str,
    ) -> Result<Option<PersonId>, HttpError> {
        let found = self.find(conn, org_id, Kind::Person, external_id).await?;
        Ok(found.map(PersonId::from_uuid))
    }

    /// The team with this external id; `None` when no team has it.
    ///
    /// # Errors
    /// The database.
    pub async fn team(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        external_id: &str,
    ) -> Result<Option<TeamId>, HttpError> {
        let found = self.find(conn, org_id, Kind::Team, external_id).await?;
        Ok(found.map(TeamId::from_uuid))
    }

    /// Adds a `pending` person linked to this directory. There is no invitation: the first sign-in through one of the
    /// organization's providers makes them active, or an admin sends a new invitation.
    ///
    /// # Errors
    /// The database.
    pub async fn add_person(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        new: &NewPerson,
        external_id: &str,
    ) -> Answered<Person> {
        allowed!(valid(external_id));
        let org_id = by.caller.org_id;
        let added = allowed!(person::add(tx, org_id, new).await.map_err(db)?);
        let id = added.id.as_uuid();
        allowed!(self.link(tx, org_id, id, Kind::Person, external_id).await?);
        self.record(
            tx,
            by,
            &org::PERSON_ADD,
            (Kind::Person, &added.id.to_string(), &added.name),
            &[],
        )
        .await?;
        Ok(Ok(added))
    }

    /// Links the person who has this address and is not deactivated; `None` when there is none. From then on the
    /// directory manages them, an organization admin too, so the plug-in asks for it only when its admin said so.
    ///
    /// # Errors
    /// The database.
    pub async fn link_person(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        address: &str,
        external_id: &str,
    ) -> Answered<Option<PersonId>> {
        allowed!(valid(external_id));
        // The database takes no NUL in a text, and nobody has such an address.
        if address.contains('\0') {
            return Ok(Ok(None));
        }
        let org_id = by.caller.org_id;
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM principals WHERE org_id = $1 AND kind = 'person' \
             AND state <> 'deactivated' AND email_key = $2 FOR NO KEY UPDATE",
        )
        .bind(org_id)
        .bind(email_key(address))
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
        let Some((id, name)) = found else {
            return Ok(Ok(None));
        };
        allowed!(self.link(tx, org_id, id, Kind::Person, external_id).await?);
        let id = PersonId::from_uuid(id);
        self.record(
            tx,
            by,
            &org::PERSON_UPDATE,
            (Kind::Person, &id.to_string(), &name),
            &[("linked", "true")],
        )
        .await?;
        Ok(Ok(Some(id)))
    }

    /// Ends the link of a person, who stays as they are and is the admins' to change again.
    ///
    /// # Errors
    /// The database.
    pub async fn unlink_person(&self, tx: &mut TenantTx, by: By<'_>, id: PersonId) -> Answered<()> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Person, Hold::Change)
                .await?
        );
        let name = allowed!(person::named(tx, org_id, id.as_uuid()).await.map_err(db)?);
        self.unlink(tx, org_id, id.as_uuid()).await?;
        self.record(
            tx,
            by,
            &org::PERSON_UPDATE,
            (Kind::Person, &id.to_string(), &name),
            &[("linked", "false")],
        )
        .await?;
        Ok(Ok(()))
    }

    /// Gives a person another name; whether it was another.
    ///
    /// # Errors
    /// The database.
    pub async fn rename_person(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: PersonId,
        name: &str,
    ) -> Answered<bool> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Person, Hold::Change)
                .await?
        );
        let patch = PersonPatch {
            name: Some(name.to_owned()),
        };
        let renamed = allowed!(
            person::rename(tx, org_id, id.as_uuid(), &IfMatch::default(), &patch)
                .await
                .map_err(db)?
        );
        let Some(name) = renamed else {
            return Ok(Ok(false));
        };
        self.record(
            tx,
            by,
            &org::PERSON_UPDATE,
            (Kind::Person, &id.to_string(), &name),
            &[],
        )
        .await?;
        Ok(Ok(true))
    }

    /// Gives a person another address ([`person::change_address`]); whether it was another.
    ///
    /// # Errors
    /// The database.
    pub async fn change_address(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: PersonId,
        address: &str,
    ) -> Answered<bool> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Person, Hold::Change)
                .await?
        );
        let (name, changed) = allowed!(
            person::change_address(tx, org_id, id.as_uuid(), address)
                .await
                .map_err(db)?
        );
        if changed {
            self.record(
                tx,
                by,
                &org::PERSON_UPDATE,
                (Kind::Person, &id.to_string(), &name),
                &[("address_changed", "true")],
            )
            .await?;
        }
        Ok(Ok(changed))
    }

    /// Deactivates a person ([`person::deactivate`]), who keeps what they own; whether they were not deactivated yet.
    ///
    /// # Errors
    /// The database.
    pub async fn deactivate_person(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: PersonId,
    ) -> Answered<bool> {
        let (org_id, actor) = (by.caller.org_id, by.caller.principal_id);
        if id.as_uuid() == actor {
            return Ok(Err(Refused::Yourself));
        }
        person::lock_admin_bindings(tx, org_id).await.map_err(db)?;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Person, Hold::Change)
                .await?
        );
        let done = allowed!(
            person::deactivate(tx, &[], org_id, id.as_uuid(), actor, None)
                .await
                .map_err(|e| store_failure(&e))?
        );
        if done.changed {
            self.record_leaving(
                tx,
                by,
                &org::PERSON_DEACTIVATE,
                (Kind::Person, &id.to_string(), &done.name),
                &[],
                &done.suspended_agents,
            )
            .await?;
        }
        Ok(Ok(done.changed))
    }

    /// Makes a deactivated person active again ([`person::reactivate`]); whether they were deactivated.
    ///
    /// # Errors
    /// The database.
    pub async fn reactivate_person(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: PersonId,
    ) -> Answered<bool> {
        let (org_id, actor) = (by.caller.org_id, by.caller.principal_id);
        // The locks of the reactivation in its order, before this one's hold of the row.
        person::lock_admin_bindings(tx, org_id).await.map_err(db)?;
        ways_in::lock_person(tx, org_id, id.as_uuid())
            .await
            .map_err(db)?;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Person, Hold::Change)
                .await?
        );
        let (name, changed) = allowed!(
            person::reactivate(tx, org_id, id.as_uuid(), actor)
                .await
                .map_err(|e| store_failure(&e))?
        );
        if changed {
            self.record(
                tx,
                by,
                &org::PERSON_REACTIVATE,
                (Kind::Person, &id.to_string(), &name),
                &[],
            )
            .await?;
        }
        Ok(Ok(changed))
    }

    /// Makes a team with no members, linked to this directory. The name follows the rule of a resource's name (letters,
    /// digits, `-` and `_`), so the plug-in turns a directory's name into one.
    ///
    /// # Errors
    /// The database.
    pub async fn create_team(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        name: &str,
        external_id: &str,
    ) -> Answered<Team> {
        allowed!(valid(external_id));
        let org_id = by.caller.org_id;
        let new = Named {
            name: name.to_owned(),
        };
        let made = allowed!(team::create(tx, org_id, &new).await.map_err(db)?);
        let id = made.id.as_uuid();
        allowed!(self.link(tx, org_id, id, Kind::Team, external_id).await?);
        self.record_team(tx, by, &org::TEAM_CREATE, &made, &[])
            .await?;
        Ok(Ok(made))
    }

    /// Links the team of this name; `None` when there is none. From then on the directory manages its name and its
    /// members, so the plug-in asks for it only when its admin said so.
    ///
    /// # Errors
    /// The database.
    pub async fn link_team(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        name: &str,
        external_id: &str,
    ) -> Answered<Option<TeamId>> {
        allowed!(valid(external_id));
        if name.contains('\0') {
            return Ok(Ok(None));
        }
        let org_id = by.caller.org_id;
        let found: Option<(Uuid, String)> = sqlx::query_as(
            "SELECT id, name FROM principals WHERE org_id = $1 AND kind = 'team' AND name_key = $2 \
             FOR NO KEY UPDATE",
        )
        .bind(org_id)
        .bind(name_key(name))
        .fetch_optional(&mut **tx)
        .await
        .map_err(db)?;
        let Some((id, name)) = found else {
            return Ok(Ok(None));
        };
        allowed!(self.link(tx, org_id, id, Kind::Team, external_id).await?);
        let id = TeamId::from_uuid(id);
        self.record(
            tx,
            by,
            &org::TEAM_UPDATE,
            (Kind::Team, &id.to_string(), &name),
            &[("linked", "true")],
        )
        .await?;
        Ok(Ok(Some(id)))
    }

    /// Ends the link of a team, which keeps its members and is the admins' to change again.
    ///
    /// # Errors
    /// The database.
    pub async fn unlink_team(&self, tx: &mut TenantTx, by: By<'_>, id: TeamId) -> Answered<()> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change)
                .await?
        );
        let Some(found) = team::row(tx, org_id, id).await.map_err(db)? else {
            return Ok(Err(Refused::NotLinked));
        };
        self.unlink(tx, org_id, id.as_uuid()).await?;
        self.record_team(tx, by, &org::TEAM_UPDATE, &found, &[("linked", "false")])
            .await?;
        Ok(Ok(()))
    }

    /// Gives a team another name; whether it was another.
    ///
    /// # Errors
    /// The database.
    pub async fn rename_team(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: TeamId,
        name: &str,
    ) -> Answered<bool> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change)
                .await?
        );
        let patch = Named {
            name: name.to_owned(),
        };
        let (renamed, changed) = allowed!(
            team::rename(tx, org_id, id, &IfMatch::default(), &patch)
                .await
                .map_err(db)?
        );
        if changed {
            self.record_team(tx, by, &org::TEAM_UPDATE, &renamed, &[])
                .await?;
        }
        Ok(Ok(changed))
    }

    /// Deletes a team with its memberships, grants and bindings ([`team::delete`]).
    ///
    /// # Errors
    /// The database.
    pub async fn delete_team(&self, tx: &mut TenantTx, by: By<'_>, id: TeamId) -> Answered<()> {
        let (org_id, actor) = (by.caller.org_id, by.caller.principal_id);
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Team, Hold::Delete)
                .await?
        );
        let (gone, removed) = allowed!(
            team::delete(tx, org_id, id, &IfMatch::default(), actor)
                .await
                .map_err(|e| store_failure(&e))?
        );
        let counts = team_routes::removed_details(&removed);
        let details: Vec<(&str, &str)> = counts.iter().map(|(k, v)| (*k, v.as_str())).collect();
        self.record_team(tx, by, &org::TEAM_DELETE, &gone, &details)
            .await?;
        Ok(Ok(()))
    }

    /// Adds a person to a team. The person needs no link.
    ///
    /// # Errors
    /// The database.
    pub async fn add_member(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: TeamId,
        person: PersonId,
    ) -> Answered<Member> {
        let org_id = by.caller.org_id;
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change)
                .await?
        );
        let added = allowed!(
            team::add_member(tx, org_id, id, &person.to_string())
                .await
                .map_err(|e| store_failure(&e))?
        );
        self.record_member(tx, by, &org::TEAM_MEMBER_ADD, id, &added, &[])
            .await?;
        Ok(Ok(added))
    }

    /// Takes a person out of a team ([`team::remove_member`]).
    ///
    /// # Errors
    /// The database.
    pub async fn remove_member(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        id: TeamId,
        person: PersonId,
    ) -> Answered<Member> {
        let (org_id, actor) = (by.caller.org_id, by.caller.principal_id);
        allowed!(
            self.own(tx, org_id, id.as_uuid(), Kind::Team, Hold::Change)
                .await?
        );
        let (removed, suspended) = allowed!(
            team::remove_member(tx, org_id, id, &person.to_string(), actor)
                .await
                .map_err(|e| store_failure(&e))?
        );
        self.record_member(tx, by, &org::TEAM_MEMBER_REMOVE, id, &removed, &suspended)
            .await?;
        Ok(Ok(removed))
    }

    async fn find(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        kind: Kind,
        external_id: &str,
    ) -> Result<Option<Uuid>, HttpError> {
        // The database takes no NUL in a text, and no link has such an id.
        if valid(external_id).is_err() {
            return Ok(None);
        }
        sqlx::query_scalar(
            "SELECT principal_id FROM directory_links \
             WHERE org_id = $1 AND source = $2 AND kind = $3 AND external_id = $4",
        )
        .bind(org_id)
        .bind(&self.source)
        .bind(kind.as_str())
        .bind(external_id)
        .fetch_optional(conn)
        .await
        .map_err(db)
    }

    /// Holds the row of a principal and checks that it is linked to this directory.
    async fn own(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        id: Uuid,
        kind: Kind,
        how: Hold,
    ) -> Answered<()> {
        if !hold(conn, org_id, id, kind, how).await.map_err(db)? {
            return Ok(Err(Refused::NotLinked));
        }
        let linked: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM directory_links \
             WHERE org_id = $1 AND principal_id = $2 AND kind = $3 AND source = $4)",
        )
        .bind(org_id)
        .bind(id)
        .bind(kind.as_str())
        .bind(&self.source)
        .fetch_one(conn)
        .await
        .map_err(db)?;
        Ok(if linked {
            Ok(())
        } else {
            Err(Refused::NotLinked)
        })
    }

    /// Links a principal whose row the caller holds. A link of a plug-in this program does not have is replaced.
    async fn link(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        id: Uuid,
        kind: Kind,
        external_id: &str,
    ) -> Answered<()> {
        let holder = self.find(conn, org_id, kind, external_id).await?;
        if holder.is_some_and(|holder| holder != id) {
            return Ok(Err(Refused::ExternalIdTaken));
        }
        let written = sqlx::query(
            "INSERT INTO directory_links (org_id, principal_id, kind, source, external_id) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (org_id, principal_id) DO UPDATE \
             SET source = EXCLUDED.source, external_id = EXCLUDED.external_id, created_at = now() \
             WHERE NOT directory_links.source = ANY($6)",
        )
        .bind(org_id)
        .bind(id)
        .bind(kind.as_str())
        .bind(&self.source)
        .bind(external_id)
        .bind(&self.sources)
        .execute(conn)
        .await;
        match written {
            Ok(done) if done.rows_affected() == 0 => Ok(Err(Refused::Linked)),
            Ok(_) => Ok(Ok(())),
            // Another transaction gave the external id away since it was looked up.
            Err(e)
                if e.as_database_error()
                    .is_some_and(|d| d.constraint() == Some(EXTERNAL_ID_KEY)) =>
            {
                Ok(Err(Refused::ExternalIdTaken))
            }
            Err(e) => Err(db(e)),
        }
    }

    /// Deletes the link of a principal that [`Self::own`] found to be this directory's.
    async fn unlink(
        &self,
        conn: &mut PgConnection,
        org_id: Uuid,
        id: Uuid,
    ) -> Result<(), HttpError> {
        sqlx::query(
            "DELETE FROM directory_links WHERE org_id = $1 AND principal_id = $2 AND source = $3",
        )
        .bind(org_id)
        .bind(id)
        .bind(&self.source)
        .execute(conn)
        .await
        .map(|_| ())
        .map_err(db)
    }

    /// Writes the record of a change of the principal `(kind, id, name)`, with this directory as its `source`.
    async fn record(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        entry: &'static RouteEntry,
        (kind, id, name): (Kind, &str, &str),
        details: &[(&str, &str)],
    ) -> Result<(), HttpError> {
        let mut all = vec![("source", self.source.as_str())];
        all.extend_from_slice(details);
        let changed = Changed {
            table: RecordTable::Organization,
            object: Object {
                kind: kind.as_str(),
                id: Some(id),
                name: Some(name),
            },
            changes: &[],
            details: &all,
            compute_id: None,
        };
        let recorder = by.recorder.clone().by(by.caller);
        recorder.record(tx, entry, &changed).await
    }

    /// [`Self::record`] with the agents the change suspended.
    async fn record_leaving(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        entry: &'static RouteEntry,
        object: (Kind, &str, &str),
        details: &[(&str, &str)],
        suspended: &[ServicePrincipalId],
    ) -> Result<(), HttpError> {
        let agents = agent::suspended_details(suspended);
        let mut all = details.to_vec();
        if let Some((count, ids)) = &agents {
            all.extend([
                ("suspended_count", count.as_str()),
                ("suspended_agents", ids.as_str()),
            ]);
        }
        self.record(tx, by, entry, object, &all).await
    }

    async fn record_team(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        entry: &'static RouteEntry,
        team: &Team,
        details: &[(&str, &str)],
    ) -> Result<(), HttpError> {
        let id = team.id.to_string();
        self.record(tx, by, entry, (Kind::Team, &id, &team.name), details)
            .await
    }

    /// The record of a member change of the team `id`, whose row the caller holds.
    async fn record_member(
        &self,
        tx: &mut TenantTx,
        by: By<'_>,
        entry: &'static RouteEntry,
        id: TeamId,
        member: &Member,
        suspended: &[ServicePrincipalId],
    ) -> Result<(), HttpError> {
        let team = team::row(tx, by.caller.org_id, id)
            .await
            .map_err(db)?
            .ok_or_else(|| HttpError(ApiError::not_found()))?;
        self.record_leaving(
            tx,
            by,
            entry,
            (Kind::Team, &id.to_string(), &team.name),
            &[("principal", member.id.as_str())],
            suspended,
        )
        .await
    }
}
