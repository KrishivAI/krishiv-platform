// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The request of a new share, its checks, and its row as `copying`.

use std::collections::BTreeMap;

use jiff::Timestamp;
use krishiv_platform_api::{store_error, time_text};
use krishiv_platform_store::StoreError;
use krishiv_platform_store::result_shares::{share_workspace, sharing_enabled};
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, PersonId, PlatformId, ResultShareId, StatementId,
};
use sqlx::PgConnection;
use uuid::Uuid;

use super::files::FORMAT_VERSION;
use super::people::{active_members, named};
use super::source::Sharer;
use super::wire::{CreateResultShare, ResultShare, ResultShareState};
use super::{
    DEFAULT_LIFE, MAX_BYTES, MAX_LIFE, MAX_LIVE, MAX_PEOPLE, MAX_WORKSPACE_BYTES, MIN_LIFE,
};
use crate::iceberg::store::{SchemaRow, Writer};
use crate::volumes::create::{CreateVolumeError, create_workspace_volumes};
use crate::volumes::hidden::WORKSPACE_SCHEMA;

/// The hidden volume of shares' files.
pub(crate) const VOLUME: &str = "__shared_results";

/// A database error as the API answers it.
pub(super) fn sql(error: sqlx::Error) -> ApiError {
    store_error(StoreError::from(error))
}

/// A request that has the right shape.
#[derive(Debug, Clone)]
pub(super) struct Wanted {
    pub(super) statement: Uuid,
    pub(super) title: String,
    /// Without repeats, in the order sent.
    pub(super) people: Vec<Uuid>,
    pub(super) ends_at: Timestamp,
}

impl Wanted {
    /// Checks what the request alone can tell: `400` with each wrong field.
    pub(super) fn checked(
        request: &CreateResultShare,
        sharer: Uuid,
        now: Timestamp,
    ) -> Result<Self, ApiError> {
        let mut problems = Vec::new();
        let mut wrong = |field: &str, problem: &str| {
            problems.push(FieldProblem {
                field: field.to_owned(),
                problem: problem.to_owned(),
            });
        };
        let statement = request.statement_id.parse::<StatementId>().ok();
        if statement.is_none() {
            wrong("statement_id", "is not a statement's id");
        }
        let title = request.title.trim();
        if title.is_empty() || title.chars().count() > 200 {
            wrong("title", "must have 1 to 200 characters");
        }
        let people = people_of(&request.people, sharer).unwrap_or_else(|problem| {
            wrong("people", problem);
            Vec::new()
        });
        let ends_at = end_of(request.ends_at.as_deref(), now).unwrap_or_else(|problem| {
            wrong("ends_at", problem);
            now
        });
        match statement {
            Some(statement) if problems.is_empty() => Ok(Self {
                statement: statement.as_uuid(),
                title: title.to_owned(),
                people,
                ends_at,
            }),
            _ => Err(ApiError::invalid_fields(
                "The share is not valid.",
                problems,
            )),
        }
    }
}

/// The ids of `sent`, each once.
pub(super) fn people_of(sent: &[String], sharer: Uuid) -> Result<Vec<Uuid>, &'static str> {
    if sent.is_empty() || sent.len() > MAX_PEOPLE {
        return Err("must name 1 to 20 people");
    }
    let mut people = Vec::with_capacity(sent.len());
    for text in sent {
        let id = text
            .parse::<PersonId>()
            .map_err(|_| "holds something that is not a person's id")?
            .as_uuid();
        if id == sharer {
            return Err("cannot name yourself");
        }
        if !people.contains(&id) {
            people.push(id);
        }
    }
    Ok(people)
}

/// When the share ends.
fn end_of(sent: Option<&str>, now: Timestamp) -> Result<Timestamp, &'static str> {
    const LIFE: &str = "must be between 1 hour and 30 days from now";
    let Some(text) = sent else {
        return now.checked_add(DEFAULT_LIFE).map_err(|_| LIFE);
    };
    let end: Timestamp = text.parse().map_err(|_| "is not a time")?;
    let life = end.duration_since(now);
    if life < MIN_LIFE || life > MAX_LIFE {
        return Err(LIFE);
    }
    Ok(end)
}

/// A share just written, `copying`.
#[derive(Debug, Clone)]
pub(super) struct Made {
    pub(super) id: Uuid,
    pub(super) volume_id: Uuid,
    pub(super) location: String,
}

/// Writes the share, after the checks that need the database.
///
/// The workspace row is held shared, so a switch-off or a deactivation comes wholly before (and is seen here) or
/// wholly after (and ends the share). The volume's row is held for the limits: two creates count one after the other.
pub(super) async fn insert(
    conn: &mut PgConnection,
    sharer: Sharer,
    wanted: &Wanted,
    (ran_at, now): (Timestamp, Timestamp),
) -> Result<Made, ApiError> {
    let Sharer {
        org_id,
        workspace_id,
        principal,
    } = sharer;
    if !share_workspace(conn, org_id, workspace_id)
        .await
        .map_err(sql)?
    {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "The workspace is closed.",
        ));
    }
    if !sharing_enabled(conn).await.map_err(sql)? {
        return Err(ApiError::new(
            ErrorCode::Conflict,
            "Sharing results is switched off in this workspace.",
        ));
    }
    let mut asked = wanted.people.clone();
    asked.push(principal);
    let active = active_members(conn, workspace_id, &asked)
        .await
        .map_err(sql)?;
    if !active.contains(&principal) {
        return Err(ApiError::permission_denied(
            "Only a person who is a member of the workspace can share a result.",
            serde_json::json!([]),
        ));
    }
    if wanted.people.iter().any(|id| !active.contains(id)) {
        // Which one is not said: ids are easy to try.
        return Err(ApiError::invalid_fields(
            "The share is not valid.",
            vec![FieldProblem {
                field: "people".to_owned(),
                problem: "holds someone who is not an active member of the workspace".to_owned(),
            }],
        ));
    }
    let (volume_id, location) = volume(conn, sharer).await?;
    limits(conn, sharer, now).await?;

    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO result_shares \
           (org_id, workspace_id, id, sharer, statement_id, title, format_version, ran_at, created_at, ends_at) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::bigint / 1000000.0), \
           to_timestamp($9::bigint / 1000000.0), to_timestamp($10::bigint / 1000000.0))",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(principal)
    .bind(wanted.statement)
    .bind(&wanted.title)
    .bind(FORMAT_VERSION)
    .bind(ran_at.as_microsecond())
    .bind(now.as_microsecond())
    .bind(wanted.ends_at.as_microsecond())
    .execute(&mut *conn)
    .await
    .map_err(sql)?;
    sqlx::query(
        "INSERT INTO result_share_people (org_id, workspace_id, share_id, principal, added_at) \
         SELECT $1, $2, $3, p, to_timestamp($5::bigint / 1000000.0) FROM unnest($4::uuid[]) AS p",
    )
    .bind(org_id)
    .bind(workspace_id)
    .bind(id)
    .bind(&wanted.people)
    .bind(now.as_microsecond())
    .execute(&mut *conn)
    .await
    .map_err(sql)?;
    Ok(Made {
        id,
        volume_id,
        location,
    })
}

/// The new share as its sharer sees it.
pub(super) async fn shown(
    conn: &mut PgConnection,
    sharer: Sharer,
    wanted: &Wanted,
    id: Uuid,
    (ran_at, now): (Timestamp, Timestamp),
) -> Result<ResultShare, ApiError> {
    let mut ids = wanted.people.clone();
    ids.push(sharer.principal);
    let mut people = named(conn, &ids).await.map_err(sql)?;
    let shared_by = people
        .pop()
        .ok_or_else(|| ApiError::new(ErrorCode::Internal, "The server failed to answer."))?;
    Ok(ResultShare {
        id: ResultShareId::from_uuid(id).to_string(),
        title: wanted.title.clone(),
        state: ResultShareState::Copying,
        shared_by,
        ran_at: time_text(ran_at.as_microsecond())?,
        created_at: time_text(now.as_microsecond())?,
        ends_at: time_text(wanted.ends_at.as_microsecond())?,
        bytes: None,
        row_count: None,
        columns: None,
        people: Some(people),
        statement_id: Some(StatementId::from_uuid(wanted.statement).to_string()),
        ended_at: None,
        end_reason: None,
    })
}

/// Refuses a share over the person's or the workspace's limit. A copy counts at its largest, the new one too.
async fn limits(conn: &mut PgConnection, sharer: Sharer, now: Timestamp) -> Result<(), ApiError> {
    let largest = i64::try_from(MAX_BYTES).unwrap_or(i64::MAX);
    let (live, bytes): (i64, i64) = sqlx::query_as(
        "SELECT count(*) FILTER (WHERE sharer = $3), \
           coalesce(sum(CASE WHEN state = 'copying' THEN $4 ELSE bytes END), 0)::bigint \
         FROM result_shares WHERE org_id = $1 AND workspace_id = $2 AND state IN ('copying', 'ready') \
           AND ends_at > to_timestamp($5::bigint / 1000000.0)",
    )
    .bind(sharer.org_id)
    .bind(sharer.workspace_id)
    .bind(sharer.principal)
    .bind(largest)
    .bind(now.as_microsecond())
    .fetch_one(conn)
    .await
    .map_err(sql)?;
    if live >= MAX_LIVE {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("You already share {MAX_LIVE} results in this workspace. End one first."),
        ));
    }
    if bytes.saturating_add(largest) > MAX_WORKSPACE_BYTES {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            "The workspace's shared results are at their limit of 5 GiB. End one first.",
        ));
    }
    Ok(())
}

/// The hidden volume's id and folder, its row held. A workspace made before the volume existed gets it here.
async fn volume(conn: &mut PgConnection, sharer: Sharer) -> Result<(Uuid, String), ApiError> {
    if let Some(found) = held_volume(conn, sharer).await? {
        return Ok(found);
    }
    let missing = || {
        ApiError::new(
            ErrorCode::Unavailable,
            "The workspace has no place for shared results yet.",
        )
    };
    let row: Option<(Uuid, Uuid, String, String, Uuid)> = sqlx::query_as(
        "SELECT s.id, s.catalog_id, s.name, s.name_key, s.owner_id FROM schemas s \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE s.org_id = $1 AND s.workspace_id = $2 AND s.name_key = $3 AND s.deleted_at IS NULL \
           AND c.kind = 'system' AND c.deleted_at IS NULL",
    )
    .bind(sharer.org_id)
    .bind(sharer.workspace_id)
    .bind(WORKSPACE_SCHEMA)
    .fetch_optional(&mut *conn)
    .await
    .map_err(sql)?;
    let (id, catalog_id, name, name_key, owner_id) = row.ok_or_else(missing)?;
    let schema = SchemaRow {
        id,
        catalog_id,
        name,
        name_key,
        owner_id,
        personal_of: None,
        properties: BTreeMap::new(),
    };
    let writer = Writer {
        org_id: sharer.org_id,
        workspace_id: sharer.workspace_id,
        principal: sharer.principal,
    };
    create_workspace_volumes(conn, writer, &schema)
        .await
        .map_err(|e| match e {
            CreateVolumeError::Store(e) => sql(e),
            _ => missing(),
        })?;
    held_volume(conn, sharer).await?.ok_or_else(missing)
}

async fn held_volume(
    conn: &mut PgConnection,
    sharer: Sharer,
) -> Result<Option<(Uuid, String)>, ApiError> {
    sqlx::query_as(
        "SELECT v.object_id, v.location FROM volumes v \
         JOIN objects o ON (o.org_id, o.workspace_id, o.id) = (v.org_id, v.workspace_id, v.object_id) \
         JOIN schemas s ON (s.org_id, s.workspace_id, s.id) = (o.org_id, o.workspace_id, o.schema_id) \
         JOIN catalogs c ON (c.org_id, c.workspace_id, c.id) = (s.org_id, s.workspace_id, s.catalog_id) \
         WHERE v.org_id = $1 AND v.workspace_id = $2 AND o.name = $3 AND o.kind = 'volume' \
           AND o.deleted_at IS NULL AND s.name = $4 AND c.kind = 'system' AND c.deleted_at IS NULL \
         FOR NO KEY UPDATE OF v",
    )
    .bind(sharer.org_id)
    .bind(sharer.workspace_id)
    .bind(VOLUME)
    .bind(WORKSPACE_SCHEMA)
    .fetch_optional(conn)
    .await
    .map_err(sql)
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn now() -> Timestamp {
        Timestamp::from_second(1_800_000_000).expect("a time")
    }

    fn request() -> CreateResultShare {
        CreateResultShare {
            statement_id: StatementId::from_uuid(Uuid::from_u128(1)).to_string(),
            title: " Sales ".to_owned(),
            people: vec![PersonId::from_uuid(Uuid::from_u128(2)).to_string()],
            ends_at: None,
        }
    }

    fn fields(request: &CreateResultShare) -> String {
        let error = Wanted::checked(request, Uuid::from_u128(9), now()).expect_err("refused");
        assert_eq!(error.status(), 400);
        format!("{error:?}")
    }

    #[test]
    fn a_share_lasts_seven_days_unless_it_says() {
        let made = Wanted::checked(&request(), Uuid::from_u128(9), now()).expect("valid");
        assert_eq!(made.title, "Sales");
        assert_eq!(made.ends_at.duration_since(now()), DEFAULT_LIFE);
    }

    #[test]
    fn a_life_is_an_hour_to_thirty_days() {
        for (life, fits) in [
            (MIN_LIFE, true),
            (MAX_LIFE, true),
            (MIN_LIFE - jiff::SignedDuration::from_secs(1), false),
            (MAX_LIFE + jiff::SignedDuration::from_secs(1), false),
        ] {
            let end = now().checked_add(life).expect("a time").to_string();
            assert_eq!(end_of(Some(&end), now()).is_ok(), fits, "{life:?}");
        }
        assert!(end_of(Some("tomorrow"), now()).is_err());
    }

    #[test]
    fn people_are_named_once_and_never_the_sharer() {
        let two = PersonId::from_uuid(Uuid::from_u128(2)).to_string();
        let me = Uuid::from_u128(9);
        assert_eq!(
            people_of(&[two.clone(), two.clone()], me),
            Ok(vec![Uuid::from_u128(2)])
        );
        assert!(people_of(&[], me).is_err());
        assert!(people_of(&vec![two; 21], me).is_err());
        assert!(people_of(&[PersonId::from_uuid(me).to_string()], me).is_err());
        assert!(people_of(&["team".to_owned()], me).is_err());
    }

    #[test]
    fn every_wrong_field_is_named() {
        let mut bad = request();
        bad.statement_id = "x".to_owned();
        bad.title = " ".to_owned();
        bad.people.clear();
        bad.ends_at = Some("x".to_owned());
        let text = fields(&bad);
        for field in ["statement_id", "title", "people", "ends_at"] {
            assert!(text.contains(field), "{field}: {text}");
        }
    }
}
