// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `GET` and `POST /secrets`, `POST /secrets/{id}:rotate` and `PATCH /secrets/{id}` (the shapes and the rules of a
//! binding are in [`crate::api::secrets`]).
//!
//! **A value goes in and never comes out.** It is read from the request, handed to the [`SecretVault`] and dropped: no
//! answer, audit record, event, log line or error here holds one.
//!
//! The secrets store is a module of this one's own layer, so its functions come in through [`SecretVault`], which the
//! program implements. Its key is asked for before the transaction opens, since the root key's service must not be
//! waited for with a connection held. A failure to get it is told only to a caller who may do the write: a caller who
//! may not gets the refusal, with its record, whether the store works or not.
//!
//! **A write that was allowed and then fails** leaves one `failed` record ([`Attempt`]), as a `PATCH` of an object does.
//! A `404` that hides a secret or schema which is there is marked, so the access check records it (`look`).

use std::sync::Arc;

use axum::extract::{Path, RawQuery};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::audited::{Attempt, Changed, Recorder};
use krishiv_platform_api::operation_routes::{signed_in, workspace_of};
use krishiv_platform_api::{
    ApiJson, ApiQuery, ApiRouter, Caller, HttpError, IfMatch, MountError, page, time_text,
};
use krishiv_platform_store::records::audit::{Object, RecordTable};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode, HiddenObject, Page, PageToken, Secret};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::writes::{SYSTEM, Traced, Write, checked, trace, version_of};
use super::{
    BYTE_ORDER, BrowseRoutes, Children, Level, Need, ROUND_ROWS, ROUNDS, Rights, Row,
    SecurableKind, Stop, Who, apart, bad_token, dotted, failure, found, id_of, internal, limit,
    live, refused, size_of, tagged, unrecorded,
};
use crate::api::secrets::{
    Binding, BindingProblem, Fields, SECRET_BINDING_FIXED, SECRET_CREATE, SECRET_PATCH,
    SECRET_ROTATE, SECRET_TOO_LARGE, SECRETS, SecretCreate, SecretItem, SecretKind, SecretPatch,
    SecretRotate,
};
use crate::trash::{BoxFuture, Limits};
use crate::{Name, NameLevel};

/// The class of a write refused because the root key's service does not answer, or the install has no root key.
pub const SECRET_KEY_UNAVAILABLE: &str = "KRISHIV_SECRET_KEY_UNAVAILABLE";
/// The class of a write refused because the organization's root key refused.
pub const SECRET_KEY_REFUSED: &str = "KRISHIV_SECRET_KEY_REFUSED";

/// How often a write starts over because the organization's key was replaced under it.
const TRIES: usize = 4;

/// The secret a write is about, and who writes.
#[derive(Debug, Clone, Copy)]
pub struct SecretOf {
    /// The workspace.
    pub workspace: Uuid,
    /// The secret's catalog object.
    pub secret: Uuid,
    /// The principal that writes.
    pub by: Uuid,
}

/// Why the vault did not take a value. No variant holds a byte of a value or a key.
#[derive(Debug)]
pub enum VaultError {
    /// The install has no root key.
    NotSet,
    /// The root key does not answer.
    Unavailable(Cause),
    /// The organization's root key refused.
    Refused,
    /// The database.
    Store(StoreError),
    /// Anything else, a fault of the server.
    Failed(Cause),
}

/// Where the values of secrets are kept.
pub trait SecretVault: Send + Sync {
    /// The key that `organization`'s values are written under now. Called with no transaction open.
    fn ready(&self, organization: Uuid) -> BoxFuture<'_, Result<Box<dyn VaultKey>, VaultError>>;
}

/// An organization's key, which writes values in the caller's transaction. When the key was replaced since it was
/// taken nothing is written, and the caller rolls back and starts over with a new one.
pub trait VaultKey: Send + Sync {
    /// Writes the first version of a secret whose object `tx` made; `false`: the key was replaced.
    fn insert<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        of: SecretOf,
        binding: &'a Binding,
        value: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>>;

    /// Writes the next version of a secret and deletes the older ones; `false`: the key was replaced.
    fn rotate<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        of: SecretOf,
        binding: &'a Binding,
        value: &'a Secret,
    ) -> BoxFuture<'a, Result<bool, VaultError>>;
}

impl From<VaultError> for ApiError {
    fn from(error: VaultError) -> Self {
        match error {
            VaultError::NotSet => Self::new(
                ErrorCode::Unavailable,
                "This install has no root key yet, so it keeps no secrets. Nothing was changed.",
            )
            .with_class(SECRET_KEY_UNAVAILABLE, None)
            .with_hint(
                "Ask the person who runs the install to make one: `KRISHIV_ROOT_KEY_FILE` in the install guide.",
            ),
            VaultError::Unavailable(cause) => Self::new(
                ErrorCode::Unavailable,
                "The key that protects secrets does not answer. Nothing was changed.",
            )
            .with_class(SECRET_KEY_UNAVAILABLE, None)
            .with_hint("Try again in a minute.")
            .with_cause(cause),
            VaultError::Refused => Self::new(
                ErrorCode::Unavailable,
                "The key that protects this organization's secrets refused. Nothing was changed.",
            )
            .with_class(SECRET_KEY_REFUSED, None)
            .with_hint("Ask whoever manages your organization's key to allow it again."),
            VaultError::Store(e) => failure(&e),
            VaultError::Failed(cause) => internal(cause),
        }
    }
}

impl From<VaultError> for Stop {
    fn from(error: VaultError) -> Self {
        ApiError::from(error).into()
    }
}

fn binding_refused(problem: BindingProblem) -> ApiError {
    match problem {
        BindingProblem::HostMissing => refused("host", "is required for a git_credential"),
        BindingProblem::HostNotAllowed => refused("host", "is for a git_credential only"),
        BindingProblem::HostInvalid => refused(
            "host",
            "is not a host such as `git.example.com` or `git.example.com:8443`: no `https://`, user or path, and \
             a name with other letters than a to z in its `xn--` form",
        ),
        BindingProblem::ValueEmpty => refused("value", "is empty"),
        BindingProblem::ValueTooLarge => {
            ApiError::payload_too_large().with_class(SECRET_TOO_LARGE, None)
        }
        BindingProblem::Fixed => ApiError::new(
            ErrorCode::InvalidRequest,
            "A secret's kind and host change only together with its value.",
        )
        .with_class(SECRET_BINDING_FIXED, None)
        .with_hint("Rotate the secret with a new value and the new kind or host."),
    }
}

/// `?schema=&kind=&page_size=&page_token=`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretsQuery {
    schema: Option<String>,
    kind: Option<String>,
    page_size: Option<u32>,
    page_token: Option<PageToken>,
}

/// Where the list goes on: after the row with these names of its catalog, schema and itself, and this id.
struct After {
    names: [String; 3],
    id: Uuid,
}

impl After {
    fn of(row: &Row) -> Result<Self, ApiError> {
        let (Some(schema), Some(name)) = (&row.s_name, &row.o_name) else {
            return Err(internal(Cause::new("a secret's row has no names")));
        };
        Ok(Self {
            names: [row.c_name.clone(), schema.clone(), name.clone()],
            id: row.id,
        })
    }

    fn read(key: &[Value]) -> Option<Self> {
        let [order, catalog, schema, name, id] = key else {
            return None;
        };
        if order.as_str() != Some(BYTE_ORDER) {
            return None;
        }
        // The database takes no U+0000 in a text.
        let text = |v: &Value| {
            v.as_str()
                .filter(|t| !t.contains('\0'))
                .map(ToOwned::to_owned)
        };
        Some(Self {
            names: [text(catalog)?, text(schema)?, text(name)?],
            id: Uuid::try_parse(id.as_str()?).ok()?,
        })
    }

    fn key(self) -> Vec<Value> {
        let [catalog, schema, name] = self.names;
        vec![
            BYTE_ORDER.into(),
            catalog.into(),
            schema.into(),
            name.into(),
            self.id.to_string().into(),
        ]
    }
}

/// One round of the workspace's secrets, by the bytes of their names, each with its facts: both from one statement, so
/// that no answer pairs a row with the facts of a later rotate. It starts from the `secrets` rows, which are few beside
/// a workspace's other objects.
///
/// It reads only what the caller may see: every secret of the schemas `$8`, and of the schemas `$9` those with an id of
/// `$10` or of the owner `$11` ([`Seen`]). The ids come as one array and the facts row by row (`OFFSET 0`), so that a
/// plan made before the tables have statistics does not read all secrets again for each one.
const LIST_SECRETS: &str = concat!(
    "WITH page AS (",
    objects!(
    list "AND o.kind = 'secret' \
          AND o.id = ANY(ARRAY(SELECT object_id FROM secrets WHERE $2::text IS NULL OR secret_kind = $2)) \
          AND (o.schema_id = ANY($8) OR (o.schema_id = ANY($9) AND (o.id = ANY($10) OR o.owner_id = $11))) \
          AND ($1::uuid IS NULL OR o.schema_id = $1) \
          AND ($3::text IS NULL OR (c.name COLLATE \"C\", s.name COLLATE \"C\", o.name COLLATE \"C\", o.id) \
                                 > ($3, $4::text, $5::text, $6::uuid)) \
          ORDER BY c.name COLLATE \"C\", s.name COLLATE \"C\", o.name COLLATE \"C\", o.id LIMIT $7"
    ),
    ") SELECT page.*, f.* FROM page CROSS JOIN LATERAL ( \
         SELECT secret_kind, host, current_version::bigint AS current_version, ",
    micros!("rotated_at"),
    "rotated_at FROM secrets WHERE object_id = page.id OFFSET 0) f \
     ORDER BY page.c_name COLLATE \"C\", page.s_name COLLATE \"C\", page.o_name COLLATE \"C\", page.id"
);

/// The live schemas that hold a secret, or the one of them with the id `$1`.
const SCHEMAS_WITH_SECRETS: &str = schemas!(
    "AND ($1::uuid IS NULL OR s.id = $1) \
     AND s.id = ANY(ARRAY(SELECT DISTINCT x.schema_id FROM objects x \
                          WHERE x.deleted_at IS NULL AND x.id = ANY(ARRAY(SELECT object_id FROM secrets))))"
);

/// Which secrets the list reads: never fewer than the caller sees, and the list still decides on each.
#[derive(Default)]
struct Seen {
    /// The schemas of which the caller sees every secret.
    whole: Vec<Uuid>,
    /// Those of which it sees the secrets in `ids` and its own.
    some: Vec<Uuid>,
    ids: Vec<Uuid>,
    owner: Option<Uuid>,
}

impl Seen {
    async fn of(tx: &mut TenantTx, rights: &Rights, schema: Option<Uuid>) -> Result<Self, Stop> {
        let schemas: Vec<Row> = sqlx::query_as(SCHEMAS_WITH_SECRETS)
            .bind(schema)
            .fetch_all(&mut **tx)
            .await?;
        let mut seen = Self::default();
        for schema in schemas {
            let foreign = schema.c_kind == "foreign";
            match rights.children(&schema.path()?, foreign, &[SecurableKind::Secret]) {
                Children::All => seen.whole.push(schema.id),
                Children::Only { ids, owner, .. } => {
                    seen.some.push(schema.id);
                    // The caller's grants on secrets are the same ones for each schema.
                    seen.ids = ids;
                    seen.owner = owner;
                }
                Children::None => {}
            }
        }
        Ok(seen)
    }
}

/// What a `secrets` row says beside its object's: never the value.
#[derive(sqlx::FromRow)]
struct Facts {
    secret_kind: String,
    host: Option<String>,
    current_version: i64,
    rotated_at: Option<i64>,
}

/// A secret of the list.
#[derive(sqlx::FromRow)]
struct Listed {
    #[sqlx(flatten)]
    row: Row,
    #[sqlx(flatten)]
    facts: Facts,
}

const FACTS: &str = concat!(
    "SELECT secret_kind, host, current_version::bigint AS current_version, ",
    micros!("rotated_at"),
    "rotated_at FROM secrets WHERE object_id = $1"
);

impl Facts {
    async fn of(tx: &mut TenantTx, id: Uuid) -> Result<Self, Stop> {
        let facts: Option<Self> = sqlx::query_as(FACTS)
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
        facts.ok_or_else(|| internal(Cause::new("a secret's object has no secret")).into())
    }

    fn binding(&self) -> Result<Binding, ApiError> {
        let kind = [SecretKind::Generic, SecretKind::GitCredential]
            .into_iter()
            .find(|kind| kind.word() == self.secret_kind)
            .ok_or_else(|| internal(Cause::new("a secret has an unknown kind")))?;
        Ok(Binding {
            kind,
            host: self.host.clone(),
        })
    }

    fn item(self, row: Row) -> Result<SecretItem, ApiError> {
        let Binding { kind, host } = self.binding()?;
        let object = row.object()?;
        Ok(SecretItem {
            id: object.id,
            schema_id: object.schema_id,
            name: object.name,
            full_name: object.full_name,
            kind,
            host,
            owner: object.owner,
            comment: object.comment,
            current_version: self.current_version,
            rotated_at: self.rotated_at.map(time_text).transpose()?,
            created_at: object.created_at,
            updated_at: object.updated_at,
            version: object.version,
        })
    }
}

/// The live securable `id` that the caller sees, else `404`; an object that is no secret is absent. A `404` that hides
/// one which is there is marked with the `privilege` the caller lacks, for the denied record: the answer is the same.
async fn look(
    tx: &mut TenantTx,
    rights: &Rights,
    level: Level,
    id: Uuid,
    privilege: &'static str,
) -> Result<Row, Stop> {
    let Some(row) = found(tx, level, id).await? else {
        return Err(ApiError::not_found().into());
    };
    let kind = row.kind()?;
    if level == Level::Object && kind != SecurableKind::Secret {
        return Err(ApiError::not_found().into());
    }
    if !row.may(rights.as_ref(), Need::See)? {
        return Err(ApiError::hidden_object(HiddenObject {
            kind: kind.word(),
            id: id.to_string(),
            privilege,
        })
        .into());
    }
    Ok(row)
}

/// The schema `write.id`, when the caller may make a secret in it.
async fn open_schema(tx: &mut TenantTx, rights: &Rights, write: &Write<'_>) -> Result<Row, Stop> {
    let schema = look(tx, rights, Level::Schema, write.id, "CREATE SECRET").await?;
    let denied = |privilege, message| {
        Err(Stop::denied(
            rights.as_ref(),
            SecurableKind::Schema,
            write.action(),
            privilege,
            message,
        ))
    };
    if schema.c_kind == "system" {
        return denied("CREATE SECRET", SYSTEM);
    }
    if rights.admin() {
        return Ok(schema);
    }
    if !rights.may_create(&schema.path()?, SecurableKind::Secret) {
        return denied(
            "CREATE SECRET",
            "You may not create a secret in this schema.",
        );
    }
    // `may_create` asks for `USE` only on what lies above the schema.
    if !schema.may(rights.as_ref(), Need::Use)? {
        return denied("USE", "You may not use this schema.");
    }
    Ok(schema)
}

/// The secret `write.id`, when the caller may change it.
async fn managed(tx: &mut TenantTx, rights: &Rights, write: &Write<'_>) -> Result<Row, Stop> {
    let row = look(tx, rights, Level::Object, write.id, "MANAGE").await?;
    let message = if row.c_kind == "system" {
        SYSTEM
    } else if row.may(rights.as_ref(), Need::Manage)? {
        return Ok(row);
    } else {
        "You may not change this secret."
    };
    Err(Stop::denied(
        rights.as_ref(),
        SecurableKind::Secret,
        write.action(),
        "MANAGE",
        message,
    ))
}

/// The same, its row locked first, so that what is decided and changed is the row as it stays.
async fn held(tx: &mut TenantTx, rights: &Rights, write: &Write<'_>) -> Result<Row, Stop> {
    sqlx::query("SELECT 1 FROM objects WHERE id = $1 FOR UPDATE")
        .bind(write.id)
        .execute(&mut **tx)
        .await?;
    managed(tx, rights, write).await
}

/// The organization's key as the last try left it: not asked for yet, or what the vault said.
type Key = Option<Result<Box<dyn VaultKey>, VaultError>>;

/// What one try of a write came to; `None`: it needs a key, or a newer one, and is made again.
type Tried = Result<Option<SecretItem>, Stop>;

/// The secret that a write is on, as its `failed` record names it; a new one has no id yet.
struct On {
    id: Option<String>,
    name: String,
}

impl On {
    /// Ends `attempt` with what it came to: commits a finished one, takes back one that is made again, and leaves a
    /// `failed` record of any other. A refusal is recorded by [`BrowseRoutes::answered`], in a transaction of its own.
    async fn ended(&self, write: &Write<'_>, attempt: Attempt, tried: Tried) -> Tried {
        let made = match tried {
            // Dropped, the attempt's transaction rolls back.
            Ok(None) => return Ok(None),
            Err(refused @ Stop::Denied { .. }) => return Err(refused),
            Ok(Some(item)) => Ok(item),
            Err(stop) => Err(unrecorded(stop)),
        };
        let on = Changed {
            table: RecordTable::Workspace,
            object: Object {
                kind: SecurableKind::Secret.word(),
                id: self.id.as_deref(),
                name: Some(&self.name),
            },
            changes: &[],
            details: &[],
            compute_id: None,
        };
        Ok(Some(
            attempt.end(write.recorder, write.entry, &on, made).await?,
        ))
    }
}

/// A new secret, its body read.
struct New<'a> {
    name: Name,
    binding: Binding,
    value: &'a Secret,
    comment: Option<&'a str>,
}

/// `None`, for another try, or the failure of the last one.
fn again(last: bool) -> Tried {
    if last { Err(started_over()) } else { Ok(None) }
}

fn started_over() -> Stop {
    internal(Cause::new(
        "the organization's key was replaced under every try of a secret's write",
    ))
    .into()
}

impl BrowseRoutes {
    async fn vault_key(&self, organization: Uuid) -> Result<Box<dyn VaultKey>, VaultError> {
        match &self.vault {
            Some(vault) => vault.ready(organization).await,
            None => Err(VaultError::NotSet),
        }
    }

    async fn secrets(
        &self,
        caller: &Caller,
        workspace: Uuid,
        raw: Option<&str>,
        query: SecretsQuery,
    ) -> Result<Page<SecretItem>, Stop> {
        let now = self.clock.now();
        let size = size_of(query.page_size)?;
        let schema = query
            .schema
            .map(|id| Uuid::try_parse(&id).map_err(|_| refused("schema", "is not a schema's id")))
            .transpose()?;
        let kinds = [SecretKind::Generic, SecretKind::GitCredential];
        if let Some(kind) = &query.kind
            && !kinds.iter().any(|known| known.word() == kind)
        {
            return Err(refused("kind", "is `generic` or `git_credential`").into());
        }
        let filters = page::filters_of(raw);
        let mut after = query
            .page_token
            .map(|token| After::read(&page::decode(&token, &filters, now)?).ok_or_else(bad_token))
            .transpose()?;
        let (mut tx, rights) = self.open(caller, workspace).await?;
        // A schema the caller does not see holds nothing it sees, so it reads as an empty one, as an absent one does.
        let seen = Seen::of(&mut tx, &rights, schema).await?;
        let mut kept: Vec<Listed> = Vec::new();
        let mut more = true;
        let mut rounds = 0;
        'page: loop {
            rounds += 1;
            let names = after.as_ref().map(|a| &a.names);
            let mut round: Vec<Listed> = sqlx::query_as(LIST_SECRETS)
                .bind(schema)
                .bind(&query.kind)
                .bind(names.map(|n| &n[0]))
                .bind(names.map(|n| &n[1]))
                .bind(names.map(|n| &n[2]))
                .bind(after.as_ref().map(|a| a.id))
                .bind(limit(ROUND_ROWS))
                .bind(&seen.whole)
                .bind(&seen.some)
                .bind(&seen.ids)
                .bind(seen.owner)
                .fetch_all(&mut *tx)
                .await?;
            // One row past the round says whether the list goes on.
            let ended = round.len() <= ROUND_ROWS;
            round.truncate(ROUND_ROWS);
            for listed in round {
                after = Some(After::of(&listed.row)?);
                if listed.row.may(rights.as_ref(), Need::See)? {
                    if kept.len() == size {
                        break 'page;
                    }
                    kept.push(listed);
                }
            }
            if ended {
                more = false;
                break;
            }
            // Only a page that holds a row can end early: its token goes on after that row. An empty one would say
            // that the caller sees no secret, so it reads on to the first one that it does.
            if rounds >= ROUNDS && !kept.is_empty() {
                break;
            }
        }
        // The token names a row of this page and no other.
        let next_page_token = match kept.last().filter(|_| more) {
            Some(last) => Some(page::encode(After::of(&last.row)?.key(), &filters, now)),
            None => None,
        };
        tx.commit().await?;
        let items = kept
            .into_iter()
            .map(|Listed { row, facts }| facts.item(row))
            .collect::<Result<_, _>>()?;
        Ok(Page {
            items,
            next_page_token,
        })
    }

    /// `POST /secrets`; `write.id` is the schema's.
    async fn create_secret(
        &self,
        write: &Write<'_>,
        body: &SecretCreate,
    ) -> Result<SecretItem, Stop> {
        let new = New {
            name: Name::new(NameLevel::Object, &body.name)
                .map_err(|e| refused("name", &e.to_string()))?,
            binding: body.binding().map_err(binding_refused)?,
            value: &body.value,
            comment: body.comment.as_deref(),
        };
        if let Some(text) = new.comment {
            checked(text)?;
        }
        // Asked for only once the caller may write: it can make the organization a key. It takes transactions of its
        // own, so none is open meanwhile, and what was decided before is decided again.
        let mut key: Key = None;
        for turn in 0..=TRIES {
            let (mut tx, rights) = self.locked(write).await?;
            let schema = open_schema(&mut tx, &rights, write).await?;
            let names = [
                Some(schema.c_name),
                schema.s_name,
                Some(new.name.name.clone()),
            ];
            let on = On {
                id: None,
                name: dotted(&names.into_iter().flatten().collect::<Vec<_>>()),
            };
            // Allowed: from here a failure takes the change back and leaves a `failed` record.
            let mut attempt = Attempt::begin(tx).await?;
            let tried = match create_with(attempt.tx(), &rights, write, &new, key.take()).await {
                Ok(None) => again(turn == TRIES),
                tried => tried,
            };
            if let Some(item) = on.ended(write, attempt, tried).await? {
                return Ok(item);
            }
            key = Some(self.vault_key(write.caller.org_id).await);
        }
        Err(started_over())
    }

    /// `POST /secrets/{id}:rotate`: a new value, and only with it a new kind or host.
    async fn rotate_secret(
        &self,
        write: &Write<'_>,
        body: &SecretRotate,
    ) -> Result<SecretItem, Stop> {
        // The key as in `create_secret`.
        let mut key: Key = None;
        for turn in 0..=TRIES {
            let (mut tx, rights) = self.locked(write).await?;
            let on = On {
                id: Some(write.id.to_string()),
                name: managed(&mut tx, &rights, write).await?.full_name(),
            };
            let mut attempt = Attempt::begin(tx).await?;
            let tried = match rotate_with(attempt.tx(), &rights, write, body, key.take()).await {
                Ok(None) => again(turn == TRIES),
                tried => tried,
            };
            if let Some(item) = on.ended(write, attempt, tried).await? {
                return Ok(item);
            }
            key = Some(self.vault_key(write.caller.org_id).await);
        }
        Err(started_over())
    }

    /// `PATCH /secrets/{id}`: the comment, nothing else.
    async fn comment_secret(
        &self,
        write: &Write<'_>,
        body: &Value,
        if_match: &IfMatch,
    ) -> Result<SecretItem, Stop> {
        let patch = SecretPatch::read(body)
            .map_err(binding_refused)?
            .ok_or_else(|| {
                ApiError::new(
                    ErrorCode::InvalidRequest,
                    "The request body is not a change of a secret.",
                )
                .with_hint("It has one field, `comment`: a text, or null to remove it.")
            })?;
        if let Some(Some(text)) = &patch.comment {
            checked(text)?;
        }
        let (mut tx, rights) = self.locked(write).await?;
        let on = On {
            id: Some(write.id.to_string()),
            name: managed(&mut tx, &rights, write).await?.full_name(),
        };
        let mut attempt = Attempt::begin(tx).await?;
        let tried = comment_on(attempt.tx(), &rights, write, patch, if_match).await;
        on.ended(write, attempt, tried.map(Some))
            .await?
            .ok_or_else(|| internal(Cause::new("a secret's comment has no answer")).into())
    }
}

/// Makes the secret in the schema `write.id`, its value written with `key`.
async fn create_with(
    tx: &mut TenantTx,
    rights: &Rights,
    write: &Write<'_>,
    new: &New<'_>,
    key: Key,
) -> Tried {
    // Held against a drop, and read again: what the decision is made on stays.
    sqlx::query("SELECT 1 FROM schemas WHERE id = $1 FOR SHARE")
        .bind(write.id)
        .execute(&mut **tx)
        .await?;
    let schema = open_schema(tx, rights, write).await?;
    if schema.c_kind == "foreign" {
        return Err(refused(
            "schema_id",
            "is a schema of a foreign catalog, which holds no secrets",
        )
        .into());
    }
    let most = Limits::default().objects;
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM (SELECT 1 FROM objects WHERE schema_id = $1 AND deleted_at IS NULL LIMIT $2) AS held",
    )
    .bind(write.id)
    .bind(most)
    .fetch_one(&mut **tx)
    .await?;
    if held >= most {
        return Err(ApiError::new(
            ErrorCode::QuotaExceeded,
            format!("The schema holds {most} objects, the most it takes."),
        )
        .with_hint("Drop what is not needed there, or use another schema.")
        .into());
    }
    let Some(key) = key.transpose()? else {
        return Ok(None);
    };
    let id = Uuid::now_v7();
    insert_object(tx, write, id, &new.name, new.comment).await?;
    let of = SecretOf {
        workspace: write.workspace,
        secret: id,
        by: write.caller.principal_id,
    };
    if !key.insert(tx, of, &new.binding, new.value).await? {
        return Ok(None);
    }
    let row = live(tx, Level::Object, id).await?;
    let full_name = row.full_name();
    let mut details = vec![("kind", new.binding.kind.word())];
    details.extend(new.binding.host.as_deref().map(|host| ("host", host)));
    trace(
        tx,
        write,
        Traced {
            event: "object.created",
            kind: SecurableKind::Secret,
            id,
            full_name: &full_name,
            seq: row.version,
            details: &details,
            facts: serde_json::json!({}),
        },
    )
    .await?;
    Ok(Some(Facts::of(tx, id).await?.item(row)?))
}

/// Writes the next version of the secret `write.id` with `key`.
async fn rotate_with(
    tx: &mut TenantTx,
    rights: &Rights,
    write: &Write<'_>,
    body: &SecretRotate,
    key: Key,
) -> Tried {
    let row = held(tx, rights, write).await?;
    let before = Facts::of(tx, write.id).await?.binding()?;
    let binding = body.binding(&before).map_err(binding_refused)?;
    let Some(key) = key.transpose()? else {
        return Ok(None);
    };
    let of = SecretOf {
        workspace: write.workspace,
        secret: write.id,
        by: write.caller.principal_id,
    };
    if !key.rotate(tx, of, &binding, &body.value).await? {
        return Ok(None);
    }
    sqlx::query("UPDATE objects SET updated_at = now(), version = version + 1 WHERE id = $1")
        .bind(write.id)
        .execute(&mut **tx)
        .await?;
    let mut changed = vec!["value"];
    if binding.kind != before.kind {
        changed.push("kind");
    }
    if binding.host != before.host {
        changed.push("host");
    }
    let text = changed.join(",");
    let mut details = vec![("changed", text.as_str()), ("kind", binding.kind.word())];
    details.extend(binding.host.as_deref().map(|host| ("host", host)));
    let full_name = row.full_name();
    let row = live(tx, Level::Object, write.id).await?;
    trace(
        tx,
        write,
        Traced {
            event: "object.altered",
            kind: SecurableKind::Secret,
            id: write.id,
            full_name: &full_name,
            seq: row.version,
            details: &details,
            facts: serde_json::json!({ "changed": changed }),
        },
    )
    .await?;
    Ok(Some(Facts::of(tx, write.id).await?.item(row)?))
}

/// Changes the comment of the secret `write.id` at the version of `if_match`.
async fn comment_on(
    tx: &mut TenantTx,
    rights: &Rights,
    write: &Write<'_>,
    patch: SecretPatch,
    if_match: &IfMatch,
) -> Result<SecretItem, Stop> {
    let mut row = held(tx, rights, write).await?;
    if_match.check(version_of(&row)?)?;
    if let Some(comment) = patch.comment {
        sqlx::query(
            "UPDATE objects SET comment = $2, updated_at = now(), version = version + 1 WHERE id = $1",
        )
        .bind(write.id)
        .bind(&comment)
        .execute(&mut **tx)
        .await?;
        row = live(tx, Level::Object, write.id).await?;
        let full_name = row.full_name();
        trace(
            tx,
            write,
            Traced {
                event: "object.altered",
                kind: SecurableKind::Secret,
                id: write.id,
                full_name: &full_name,
                seq: row.version,
                details: &[("changed", "comment")],
                facts: serde_json::json!({ "changed": ["comment"] }),
            },
        )
        .await?;
    }
    Ok(Facts::of(tx, write.id).await?.item(row)?)
}

/// The catalog object of a new secret of the caller in the schema `write.id`.
async fn insert_object(
    tx: &mut TenantTx,
    write: &Write<'_>,
    id: Uuid,
    name: &Name,
    comment: Option<&str>,
) -> Result<(), Stop> {
    let made = sqlx::query(
        "INSERT INTO objects (org_id, workspace_id, id, schema_id, kind, ns_class, name, name_key, owner_id, \
                              created_by, comment) \
         VALUES ($1, $2, $3, $4, 'secret', 'secret', $5, $6, $7, $7, $8)",
    )
    .bind(write.caller.org_id)
    .bind(write.workspace)
    .bind(id)
    .bind(write.id)
    .bind(&name.name)
    .bind(&name.key)
    .bind(write.caller.principal_id)
    .bind(comment)
    .execute(&mut **tx)
    .await;
    match made {
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(db)) if db.code().as_deref() == Some("23505") => {
            Err(ApiError::new(
                ErrorCode::Conflict,
                "A live secret of the schema has this name.",
            )
            .with_hint("Choose a free name, or rotate that secret to give it a new value.")
            .into())
        }
        Err(e) => Err(e.into()),
    }
}

/// Mounts the secrets' routes on `router`.
pub(super) fn mount<S>(
    router: ApiRouter<S>,
    browse: &BrowseRoutes,
) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
{
    let [list, create, rotate, patch] = [(); 4].map(|()| browse.clone());
    router
        .mount(
            &SECRETS,
            move |caller: Who,
                  Path(ws): Path<String>,
                  RawQuery(raw): RawQuery,
                  ApiQuery(q): ApiQuery<SecretsQuery>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let page = list.secrets(&caller, workspace, raw.as_deref(), q).await;
                page.map(axum::Json).map_err(unrecorded)
            },
        )?
        .mount(
            &SECRET_CREATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path(ws): Path<String>,
                  ApiJson(Fields(body)): ApiJson<Fields<SecretCreate>>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = Uuid::try_parse(&body.schema_id)
                    .map_err(|_| HttpError(refused("schema_id", "is not a schema's id")))?;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &SECRET_CREATE,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let done = create.create_secret(&write, &body).await;
                    let item = create
                        .answered(done, &caller, workspace, id, &recorder)
                        .await?;
                    Ok((StatusCode::CREATED, axum::Json(item)).into_response())
                })
                .await
            },
        )?
        .mount(
            &SECRET_ROTATE,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  ApiJson(Fields(body)): ApiJson<Fields<SecretRotate>>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &SECRET_ROTATE,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let done = rotate.rotate_secret(&write, &body).await;
                    let item = rotate
                        .answered(done, &caller, workspace, id, &recorder)
                        .await?;
                    Ok((StatusCode::OK, axum::Json(item)).into_response())
                })
                .await
            },
        )?
        .mount(
            &SECRET_PATCH,
            move |caller: Who,
                  recorder: Recorder,
                  Path((ws, id)): Path<(String, String)>,
                  if_match: IfMatch,
                  ApiJson(body): ApiJson<Value>| async move {
                let caller = signed_in(caller).map_err(HttpError)?;
                let workspace = workspace_of(&ws).map_err(HttpError)?;
                let id = id_of(&id).map_err(HttpError)?;
                apart(async move {
                    let write = Write {
                        caller: &caller,
                        workspace,
                        id,
                        entry: &SECRET_PATCH,
                        recorder: &recorder,
                        reservation: None,
                    };
                    let done = patch.comment_secret(&write, &body, &if_match).await;
                    let item = patch
                        .answered(done, &caller, workspace, id, &recorder)
                        .await?;
                    Ok(tagged(item.version, item))
                })
                .await
            },
        )
}

impl BrowseRoutes {
    /// The same routes, keeping the values of secrets in `vault`; without one a secret's create and rotate answer
    /// `503`.
    #[must_use]
    pub fn with_vault(self, vault: Arc<dyn SecretVault>) -> Self {
        Self {
            vault: Some(vault),
            ..self
        }
    }
}
