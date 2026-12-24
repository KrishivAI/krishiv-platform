// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Views over the Iceberg REST catalog (CT-T12 part 1): list, create, load, check, replace, drop and rename, as the
//! specification has them.
//!
//! **Where a view lives:** its metadata document is a column of its row ([`store`]), so a view needs no storage and no
//! file is written. Two costs follow. The `metadata-location` of an answer names no file: a client reads the document
//! from the answer, and the location only changes when the document does. And another catalog cannot take such a view
//! over by its location (`register-view`).
//!
//! **Who may do what:** a list and a `HEAD` need only visibility; a load `READ` on the view; a create `CREATE VIEW` on
//! the namespace; a replace, a drop and a rename `MANAGE` on the view, and a rename also `CREATE VIEW` on the target.
//! A view that runs with its owner's rights (`security` = `definer`, the default) lends them to its readers, so only
//! its owner changes what it runs or whose rights it runs with ([`metadata::Change::owner_only`]).
//!
//! **Names:** tables and views of a namespace share one set of names. A view's name is a `404` for the table routes,
//! and a table's name one for these.
//!
//! **Whose rights:** another client takes the text from the load and runs it with its own caller's rights. Only our
//! engine can honour `definer`.

pub mod metadata;
pub mod store;

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{Path, State};
use axum::response::Response;
use uuid::Uuid;

pub use self::store::ViewRow;

use self::metadata::{CommitViewRequest, CreateViewRequest, ViewMetadata, own_location};
use super::address::{
    existing_namespace, levels_of_table, namespace_from_levels, namespace_from_path,
    namespace_of_table,
};
use super::commit::admission::admit;
use super::commit::route::now_ms;
use super::commit::swap::Committer;
use super::error::IcebergError;
use super::gate::{Kind, Object, Verb};
use super::routes::{
    Asked, Call, Caught, Found, IcebergState, Params, Scope, Want, body, caller, json, no_content,
    open, open_for, paging, params, path,
};
use super::store::SchemaRow;
use super::trace::{self, Act, Subject};
use super::wire::{ListTablesResponse, LoadTableResponse, RenameTableRequest, TableIdentifier};

/// The segments of a view's path: the prefix, the namespace and the view.
type ViewPath = Result<Path<(String, String, String)>, PathRejection>;

/// The segments of a namespace's path: the prefix and the namespace.
type NamespacePath = Result<Path<(String, String)>, PathRejection>;

impl Scope {
    async fn look_view(
        &mut self,
        schema: &SchemaRow,
        name: &str,
    ) -> Result<Found<ViewRow>, IcebergError> {
        let Some(view) = store::find_view(&mut self.tx, schema.id, name).await? else {
            return Ok(Found::Absent);
        };
        let seen = self.view.sees(Object::View {
            catalog: &self.catalog,
            schema,
            view: &view,
        });
        Ok(if seen {
            Found::Seen(view)
        } else {
            Found::Hidden(Subject::view(&self.catalog, schema, &view))
        })
    }

    /// The view `name` of `schema` for a call whose refusal is recorded: one the caller does not see is the `404` of an
    /// absent one, and leaves the record of `want`.
    async fn view_for(
        mut self,
        want: &Want<'_>,
        schema: &SchemaRow,
        name: &str,
    ) -> Result<(Self, ViewRow), IcebergError> {
        let hidden = match self.look_view(schema, name).await? {
            Found::Seen(view) => return Ok((self, view)),
            Found::Hidden(subject) => Some(subject),
            Found::Absent => None,
        };
        Err(self.missing(want, hidden, no_view(schema, name)).await)
    }

    /// Lets the call of `want` through when the caller holds its verb on `view`, or on `schema` when there is none;
    /// else the `403`, once its record is committed.
    async fn allowed(
        self,
        want: &Want<'_>,
        schema: &SchemaRow,
        view: Option<&ViewRow>,
        what: &str,
    ) -> Result<Self, IcebergError> {
        let catalog = &self.catalog;
        let object = match view {
            Some(view) => Object::View {
                catalog,
                schema,
                view,
            },
            None => Object::Schema { catalog, schema },
        };
        match self.require(want.verb, object, what) {
            Ok(()) => Ok(self),
            Err(no) => Err(self.turned_away(want, schema, view, no).await),
        }
    }

    /// The refusal `no` of the call of `want`, once its record is committed.
    async fn turned_away(
        self,
        want: &Want<'_>,
        schema: &SchemaRow,
        view: Option<&ViewRow>,
        no: IcebergError,
    ) -> IcebergError {
        let asked = Asked {
            act: want.act,
            verb: want.verb,
            subject: match view {
                Some(view) => Subject::view(&self.catalog, schema, view),
                None => Subject::schema(&self.catalog, schema),
            },
        };
        self.refused(want.state, want.support_id, &asked, no).await
    }
}

/// The `404` of a view's name in `schema`.
fn no_view(schema: &SchemaRow, name: &str) -> IcebergError {
    IcebergError::NoSuchView(format!("{}.{name}", schema.name))
}

/// A view's `404` where the address helpers of the tables answer a table's: under a nested namespace.
fn as_view(e: IcebergError) -> IcebergError {
    match e {
        IcebergError::NoSuchTable(name) => IcebergError::NoSuchView(name),
        e => e,
    }
}

fn answer(location: String, metadata: &ViewMetadata) -> Result<Response, IcebergError> {
    let metadata = serde_json::to_value(metadata)
        .map_err(|e| IcebergError::BadRequest(format!("the view's metadata: {e}")))?;
    Ok(json(LoadTableResponse {
        metadata_location: Some(location),
        metadata,
        config: serde_json::Map::new(),
    }))
}

pub(crate) async fn list_views(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: NamespacePath,
    raw: Result<Params, QueryRejection>,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let query = params(raw)?;
        let mut scope = open(&state, caller, &cap, &prefix).await?;
        let schema = scope.schema(&existing_namespace(&namespace)?).await?;
        let (after, size) = paging(&query, schema.id)?;
        let catalog = &scope.catalog;
        let access = &scope.view;
        let parent = Object::Schema {
            catalog,
            schema: &schema,
        };
        let page = store::list_views(
            &mut scope.tx,
            schema.id,
            after,
            size,
            &access.views(parent),
            &|view| {
                access.sees(Object::View {
                    catalog,
                    schema: &schema,
                    view,
                })
            },
        )
        .await?;
        if page.truncated {
            state.truncated("views", schema.id, support_id);
        }
        Ok(json(ListTablesResponse {
            next_page_token: page.next,
            identifiers: page
                .items
                .into_iter()
                .map(|view| TableIdentifier {
                    namespace: vec![schema.name.clone()],
                    name: view.name,
                })
                .collect(),
        }))
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

pub(crate) async fn create_view(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: NamespacePath,
    request: Result<Json<CreateViewRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace) = path(segments)?;
        let request = body(request)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::CreateView,
            verb: Verb::Create(Kind::View),
        };
        let scope = open_for(&want, caller.clone(), &cap, &prefix).await?;
        let namespace = namespace_from_path(&namespace)?;
        let (scope, schema) = scope.schema_for(&want, &namespace).await?;
        let mut scope = scope
            .allowed(&want, &schema, None, "creating a view here")
            .await?;
        if scope.catalog.read_only() {
            return Err(IcebergError::ReadOnlyCatalog);
        }
        if scope.catalog.kind != "managed" {
            return Err(IcebergError::NotOffered(
                "creating a view in a catalog that is not managed",
            ));
        }
        admitted(&state, &caller, &mut scope, &schema).await?;
        let id = Uuid::new_v4();
        let root = state
            .commits
            .managed_root(scope.writer.org_id, scope.writer.workspace_id);
        let folder = store::view_folder(&root, scope.writer, &schema, id);
        if let Some(asked) = &request.location {
            own_location(asked, &folder)?;
        }
        let name = request.name.clone();
        let (metadata, security) = ViewMetadata::new(request, Uuid::new_v4(), folder, now_ms())?;
        let (view, location) = store::insert_view(
            &mut scope.tx,
            scope.writer,
            &schema,
            id,
            &name,
            &metadata,
            security,
        )
        .await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::CreateView,
            &Subject::view(&scope.catalog, &schema, &view),
            1,
            &[("security", security.as_str().into())],
        )
        .await?;
        scope.tx.commit().await?;
        answer(location, &metadata)
    }
    .await;
    state.answer_as(&support_id, result)
}

/// Whether the organization may write now (its plan, a freeze), read again in the write's transaction.
async fn admitted(
    state: &IcebergState,
    caller: &krishiv_platform_api::Caller,
    scope: &mut Scope,
    schema: &SchemaRow,
) -> Result<(), IcebergError> {
    let by = Committer::caller(caller, scope.token());
    let flags = state
        .commits
        .recheck(caller.org_id, &by)
        .flags(&mut scope.tx, &[schema.id])
        .await?;
    Ok(admit(&flags)?)
}

pub(crate) async fn load_view(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: ViewPath,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, name) = path(segments)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::LoadView,
            verb: Verb::Read,
        };
        let scope = open_for(&want, caller, &cap, &prefix).await?;
        let namespace = namespace_of_table(&namespace, &name).map_err(as_view)?;
        let (scope, schema) = scope.schema_for(&want, &namespace).await?;
        let (scope, view) = scope.view_for(&want, &schema, &name).await?;
        let mut scope = scope
            .allowed(&want, &schema, Some(&view), "reading this view")
            .await?;
        let stored = store::read_view(&mut scope.tx, view.id)
            .await?
            .ok_or_else(|| no_view(&schema, &name))?;
        answer(stored.metadata_location, &stored.metadata)
    }
    .await;
    state.answer_as(&support_id, result)
}

pub(crate) async fn view_exists(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: ViewPath,
) -> Response {
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, name) = path(segments)?;
        let mut scope = open(&state, caller, &cap, &prefix).await?;
        let namespace = namespace_of_table(&namespace, &name).map_err(as_view)?;
        let schema = scope.schema(&namespace).await?;
        match scope.look_view(&schema, &name).await? {
            Found::Seen(_) => Ok(no_content()),
            Found::Hidden(_) | Found::Absent => Err(no_view(&schema, &name)),
        }
    }
    .await;
    state.answer_as(&support_id.to_string(), result)
}

pub(crate) async fn replace_view(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: ViewPath,
    request: Result<Json<CommitViewRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, name) = path(segments)?;
        let request = body(request)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::ReplaceView,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller.clone(), &cap, &prefix).await?;
        let namespace = namespace_of_table(&namespace, &name).map_err(as_view)?;
        let (scope, schema) = scope.schema_for(&want, &namespace).await?;
        let (scope, view) = scope.view_for(&want, &schema, &name).await?;
        let mut scope = scope
            .allowed(&want, &schema, Some(&view), "replacing this view")
            .await?;
        if scope.catalog.read_only() {
            return Err(IcebergError::ReadOnlyCatalog);
        }
        admitted(&state, &caller, &mut scope, &schema).await?;
        let stored = store::lock_view(&mut scope.tx, view.id)
            .await?
            .ok_or_else(|| no_view(&schema, &name))?;
        let change = stored
            .metadata
            .changed(stored.security, request, now_ms())?;
        if let Some(what) = change.owner_only
            && scope.writer.principal != stored.owner_id
        {
            let no = IcebergError::ViewOwnerOnly(what);
            return Err(scope.turned_away(&want, &schema, Some(&view), no).await);
        }
        if change.metadata == stored.metadata && change.security == stored.security {
            return answer(stored.metadata_location, &stored.metadata);
        }
        let (location, version) =
            store::replace_view(&mut scope.tx, view.id, &change.metadata, change.security).await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::ReplaceView,
            &Subject::view(&scope.catalog, &schema, &view),
            version,
            &[("security", change.security.as_str().into())],
        )
        .await?;
        scope.tx.commit().await?;
        answer(location, &change.metadata)
    }
    .await;
    state.answer_as(&support_id, result)
}

pub(crate) async fn drop_view(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    segments: ViewPath,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let (prefix, namespace, name) = path(segments)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::DropView,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &prefix).await?;
        let namespace = namespace_of_table(&namespace, &name).map_err(as_view)?;
        let (scope, schema) = scope.schema_for(&want, &namespace).await?;
        let (scope, view) = scope.view_for(&want, &schema, &name).await?;
        let mut scope = scope
            .allowed(&want, &schema, Some(&view), "dropping this view")
            .await?;
        let version = store::drop_view(
            &mut scope.tx,
            scope.writer,
            &scope.catalog,
            &view,
            state.trash_micros,
        )
        .await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::DropView,
            &Subject::view(&scope.catalog, &schema, &view),
            version,
            &[("in_trash", true.into())],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}

pub(crate) async fn rename_view(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    prefix: Result<Path<String>, PathRejection>,
    request: Result<Json<RenameTableRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = async {
        let (caller, cap) = caller(caught)?;
        let want = Want {
            state: &state,
            support_id: &support_id,
            act: Act::RenameView,
            verb: Verb::Manage,
        };
        let scope = open_for(&want, caller, &cap, &path(prefix)?).await?;
        let request = body(request)?;
        let source =
            levels_of_table(&request.source.namespace, &request.source.name).map_err(as_view)?;
        let (scope, from) = scope.schema_for(&want, &source).await?;
        let (scope, view) = scope.view_for(&want, &from, &request.source.name).await?;
        let scope = scope
            .allowed(&want, &from, Some(&view), "renaming this view")
            .await?;
        let want = Want {
            verb: Verb::Create(Kind::View),
            ..want
        };
        let destination = namespace_from_levels(&request.destination.namespace)?;
        let (scope, to) = scope.schema_for(&want, &destination).await?;
        let mut scope = scope
            .allowed(&want, &to, None, "moving a view into this namespace")
            .await?;
        let (name, version) = store::rename_view(
            &mut scope.tx,
            &scope.catalog,
            &view,
            &to,
            &request.destination.name,
        )
        .await?;
        let by = scope.by(&support_id);
        trace::done(
            &mut scope.tx,
            by,
            Act::RenameView,
            &Subject::view(&scope.catalog, &from, &view),
            version,
            &[(
                "new_name",
                trace::table_name(&scope.catalog, &to, &name).into(),
            )],
        )
        .await?;
        scope.tx.commit().await?;
        Ok(no_content())
    }
    .await;
    state.answer_as(&support_id, result)
}
