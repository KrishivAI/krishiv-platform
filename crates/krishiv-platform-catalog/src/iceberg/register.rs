// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! `registerTable`: `POST /v1/{prefix}/namespaces/{namespace}/register`. A registered table brings a history no
//! commit of ours checked, so a **managed catalog refuses it** (`KRISHIV_REGISTER_NOT_ALLOWED`, `400`); the
//! caller needs `CREATE TABLE` on the namespace first, as for a create, its name passes the one create check
//! (reserved names are `400`), and the `system` catalog takes no write at all. `overwrite` is parsed but not
//! used: when the external path lands, an `overwrite: true` must still need the drop's verb on the table it
//! replaces.
//!
//! **Not here yet:** registering in an external catalog, where every snapshot of the registered metadata passes
//! step 5's check, manifests included, before the row is written. It needs external tables (a location inside
//! an external location), which nothing creates yet; until then such a catalog answers `501`.
//! A history cannot be registered in parts, so that check needs its own read bound and message, not a commit's
//! (`CommitLimits::max_read`, "commit fewer snapshots or files at a time").

use axum::Json;
use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::extract::{Path, State};
use axum::response::Response;

use crate::iceberg::address::namespace_from_path;
use crate::iceberg::error::IcebergError;
use crate::iceberg::gate::{Kind, Object, Verb};
use crate::iceberg::routes::{
    Asked, Call, Caught, IcebergState, Want, body, caller, open_for, path,
};
use crate::iceberg::trace::{Act, Subject};
use crate::iceberg::wire::RegisterTableRequest;
use crate::names::{Name, NameLevel};

pub(crate) async fn register_table(
    State(state): State<IcebergState>,
    Call(support_id): Call,
    caught: Caught,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Result<Json<RegisterTableRequest>, JsonRejection>,
) -> Response {
    let support_id = support_id.to_string();
    let result = register(&state, caught, names, request, &support_id).await;
    state.answer_as(&support_id, result)
}

async fn register(
    state: &IcebergState,
    caught: Caught,
    names: Result<Path<(String, String)>, PathRejection>,
    request: Result<Json<RegisterTableRequest>, JsonRejection>,
    support_id: &str,
) -> Result<Response, IcebergError> {
    let (caller, cap) = caller(caught)?;
    let (prefix, namespace) = path(names)?;
    let request = body(request)?;
    let want = Want {
        state,
        support_id,
        act: Act::RegisterTable,
        verb: Verb::Create(Kind::Table),
    };
    let scope = open_for(&want, caller, &cap, &prefix).await?;
    if scope.catalog.read_only() {
        return Err(IcebergError::ReadOnlyCatalog);
    }
    let namespace = namespace_from_path(&namespace)?;
    let (scope, schema) = scope.schema_for(&want, &namespace).await?;
    if let Err(no) = scope.require(
        Verb::Create(Kind::Table),
        Object::Schema {
            catalog: &scope.catalog,
            schema: &schema,
        },
        "registering a table here",
    ) {
        let asked = Asked {
            act: Act::RegisterTable,
            verb: Verb::Create(Kind::Table),
            subject: Subject::schema(&scope.catalog, &schema),
        };
        return Err(scope.refused(state, support_id, &asked, no).await);
    }
    Name::new(NameLevel::Object, &request.name)?;
    if scope.catalog.kind == "managed" {
        return Err(IcebergError::RegisterNotAllowed);
    }
    Err(IcebergError::NotOffered(
        "registering a table in a catalog that is not managed",
    ))
}
