// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Saved queries, dashboards and alerts as objects of a `krishiv.yaml` project.
//!
//! A project manages the whole document, so the managed fields of an object are the fields of its
//! document as `fields_of` writes them. The check of a file, the read of the live object and the
//! export all use that one form: an object that is exported and deployed unchanged has an empty
//! plan.
//!
//! The check needs no database. Whether the saved query that a dashboard or an alert names exists
//! is known only when the project is applied, because the project may create it in the same
//! deployment.

use std::marker::PhantomData;

use krishiv_platform_api::project_kind::{
    KindAction, KindChange, KindFuture, KindObject, ManagedFields, NeededRight, ProjectKind,
};
use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, ErrorCode, FieldProblem};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::alert::Alert;
use crate::alert_store::{self, ALERT, AlertError, Saved};
use crate::document::{DocumentError, check_name};
use crate::routes::refused;
use crate::store::{self, Document, Kind, StoreError};

/// The field a problem is reported on when it belongs to no single field.
const WHOLE: &str = "document";

/// The answer to a change: a deployment does not make, change or delete these objects yet.
fn not_applied<'a>() -> KindFuture<'a, Option<KindObject>> {
    Box::pin(async {
        Err(ApiError::new(
            ErrorCode::Conflict,
            "a deployment cannot change saved queries, dashboards or alerts yet",
        ))
    })
}

/// A saved query or a dashboard as a project object.
#[derive(Debug)]
pub struct DocumentKind<D>(PhantomData<fn() -> D>);

impl<D> DocumentKind<D> {
    /// The kind of the documents `D`.
    #[must_use]
    pub const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<D> Default for DocumentKind<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D> ProjectKind for DocumentKind<D>
where
    D: Document + Serialize + DeserializeOwned + Send + 'static,
{
    fn kind(&self) -> &'static str {
        D::KIND.word()
    }

    fn check(&self, name: &str, spec: &Value) -> Result<ManagedFields, Vec<FieldProblem>> {
        checked::<D>(name, spec, |document| {
            match store::check_save(None, document) {
                Ok(()) => Ok(()),
                Err(StoreError::Invalid(error)) => {
                    Err(problem(field_of(D::KIND, &error), error.to_string()))
                }
                Err(error) => Err(problem(WHOLE, error.to_string())),
            }
        })
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, Option<KindObject>> {
        Box::pin(async move {
            let document = store::live_document::<D>(tx, id).await.map_err(refused)?;
            document.map(|document| object(&document)).transpose()
        })
    }

    fn named<'a>(&'a self, tx: &'a mut TenantTx, name: &'a str) -> KindFuture<'a, Option<Uuid>> {
        Box::pin(async move { store::live_id(tx, D::KIND, name).await.map_err(refused) })
    }

    fn rights(&self, ws: &str, action: KindAction, _name: &str) -> Vec<NeededRight> {
        rights(D::KIND.word(), ws, action)
    }

    fn lock<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, ()> {
        Box::pin(async move { store::lock_by_id(tx, D::KIND, id).await.map_err(refused) })
    }

    fn apply<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _change: KindChange<'a>,
    ) -> KindFuture<'a, Option<KindObject>> {
        not_applied()
    }
}

/// An alert as a project object.
#[derive(Debug, Default)]
pub struct AlertKind;

impl ProjectKind for AlertKind {
    fn kind(&self) -> &'static str {
        ALERT
    }

    fn check(&self, name: &str, spec: &Value) -> Result<ManagedFields, Vec<FieldProblem>> {
        checked::<Alert>(name, spec, |document| {
            let saved = Saved {
                document,
                // The version of the saved query is not part of what the check looks at.
                query_version: 0,
                note: None,
            };
            alert_store::check(saved).map_err(|error| {
                let field = match &error {
                    AlertError::Store(StoreError::Invalid(error)) => alert_field_of(error),
                    AlertError::Destinations => "destinations",
                    AlertError::Parameter(_) => "parameters",
                    _ => WHOLE,
                };
                problem(field, error.to_string())
            })
        })
    }

    fn read<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, Option<KindObject>> {
        Box::pin(async move {
            let document = alert_store::live_document(tx, id).await.map_err(refused)?;
            document.map(|document| object(&document)).transpose()
        })
    }

    fn named<'a>(&'a self, tx: &'a mut TenantTx, name: &'a str) -> KindFuture<'a, Option<Uuid>> {
        Box::pin(async move { alert_store::live_id(tx, name).await.map_err(refused) })
    }

    fn rights(&self, ws: &str, action: KindAction, _name: &str) -> Vec<NeededRight> {
        rights(ALERT, ws, action)
    }

    fn lock<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, ()> {
        Box::pin(async move { alert_store::lock_by_id(tx, id).await.map_err(refused) })
    }

    fn apply<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _change: KindChange<'a>,
    ) -> KindFuture<'a, Option<KindObject>> {
        not_applied()
    }
}

/// The fields of `document`, in the one form that the check, the live read and the export share.
///
/// # Errors
///
/// When the document does not write as an object, which no document of this crate does.
pub(crate) fn fields_of<D: Serialize>(document: &D) -> Result<ManagedFields, serde_json::Error> {
    serde_json::from_value(serde_json::to_value(document)?)
}

/// The live object of `document`. Its version is a digest of the managed fields, so it moves
/// exactly when one of them does.
fn object<D: Serialize>(document: &D) -> Result<KindObject, ApiError> {
    let json = |error| refused(StoreError::Json(error));
    let fields = fields_of(document).map_err(json)?;
    let bytes = serde_json::to_vec(&fields).map_err(json)?;
    let version = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Ok(KindObject { version, fields })
}

/// The right that `action` needs. It is asked for the workspace and not for the one object, so a
/// person who may change an object only because they made it needs the right as well.
fn rights(kind: &'static str, ws: &str, action: KindAction) -> Vec<NeededRight> {
    let verb = match action {
        KindAction::Create => "create",
        KindAction::Update => "write",
        KindAction::Delete => "manage",
    };
    vec![NeededRight {
        verb,
        resource_kind: kind,
        params: vec![("ws".to_owned(), ws.to_owned())],
    }]
}

fn problem(field: &str, problem: impl Into<String>) -> FieldProblem {
    FieldProblem {
        field: field.to_owned(),
        problem: problem.into(),
    }
}

/// The managed fields of `spec`, or every problem that can be told apart: the name's, each field
/// that does not read, and when all of them read, the first rule the document breaks.
fn checked<D: Serialize + DeserializeOwned>(
    name: &str,
    spec: &Value,
    rules: impl FnOnce(&D) -> Result<(), FieldProblem>,
) -> Result<ManagedFields, Vec<FieldProblem>> {
    let mut problems = Vec::new();
    if let Err(error) = check_name(name) {
        problems.push(problem("name", error.to_string()));
    }
    match read_spec::<D>(spec) {
        Err(found) => problems.extend(found),
        Ok(document) => {
            if let Err(found) = rules(&document) {
                problems.push(found);
            } else if problems.is_empty() {
                return fields_of(&document).map_err(|error| vec![problem(WHOLE, reason(&error))]);
            }
        }
    }
    Err(problems)
}

/// A key that no document has and that sorts after every key a file can hold.
const LAST: &str = "\u{10FFFF}";

/// Reads a document. `serde` stops at the first mistake, so when the whole does not read, each
/// field is read by itself.
fn read_spec<D: DeserializeOwned>(spec: &Value) -> Result<D, Vec<FieldProblem>> {
    let Value::Object(fields) = spec else {
        return Err(vec![problem(WHOLE, "must be a mapping of fields")]);
    };
    let whole = match parse::<D>(fields.clone()) {
        Ok(document) => return Ok(document),
        Err(error) => error,
    };
    let mut problems = Vec::new();
    let mut rest = Map::new();
    for (field, value) in fields {
        match field_error::<D>(field, value) {
            None => {
                rest.insert(field.clone(), value.clone());
            }
            Some(error) => {
                let unknown = quoted(&error.to_string(), "unknown field `") == Some(field.as_str());
                problems.push(problem(
                    field,
                    if unknown {
                        "is not a field of this kind of object".to_owned()
                    } else {
                        reason(&error)
                    },
                ));
            }
        }
    }
    // Only the first missing field is known. One that did not read is absent from `rest` too, and
    // has its problem already.
    if let Err(error) = parse::<D>(rest)
        && let Some(missing) = quoted(&error.to_string(), "missing field `")
        && !fields.contains_key(missing)
    {
        problems.push(problem(missing, "is missing"));
    }
    if problems.is_empty() {
        problems.push(problem(WHOLE, reason(&whole)));
    }
    Err(problems)
}

fn parse<D: DeserializeOwned>(fields: Map<String, Value>) -> Result<D, serde_json::Error> {
    serde_json::from_value(Value::Object(fields))
}

/// Why `value` does not read as `field`. Every document refuses unknown fields, so a field that
/// reads is followed by the refusal of [`LAST`], before any missing field is looked for.
fn field_error<D: DeserializeOwned>(field: &str, value: &Value) -> Option<serde_json::Error> {
    let mut one = Map::new();
    one.insert(field.to_owned(), value.clone());
    one.insert(LAST.to_owned(), Value::Null);
    let error = parse::<D>(one).err()?;
    (quoted(&error.to_string(), "unknown field `") != Some(LAST)).then_some(error)
}

/// The text between `before` at the start of `message` and the next backtick.
fn quoted<'a>(message: &'a str, before: &str) -> Option<&'a str> {
    Some(message.strip_prefix(before)?.split_once('`')?.0)
}

/// What was expected. The rest of `serde`'s message can quote the value, and a file can hold a
/// secret in the wrong place.
fn reason(error: &serde_json::Error) -> String {
    match error.to_string().rsplit_once(", expected ") {
        Some((_, expected)) => format!("does not read: expected {expected}"),
        None => "does not read".to_owned(),
    }
}

/// The field of a saved query or a dashboard that `error` is about.
fn field_of(kind: Kind, error: &DocumentError) -> &'static str {
    match error {
        DocumentError::Version(_) => "version",
        DocumentError::NoTitle => "title",
        DocumentError::Sql => "sql",
        DocumentError::TimeRange => "time_range",
        DocumentError::Grid(_)
        | DocumentError::Overlap(..)
        | DocumentError::SourceViz(_)
        | DocumentError::Columns(_)
        | DocumentError::PanelSql(_) => "panels",
        DocumentError::ListValues(_) | DocumentError::Reserved(_) | DocumentError::Default(_) => {
            match kind {
                Kind::SavedQuery => "parameters",
                Kind::Dashboard => "variables",
            }
        }
        _ => WHOLE,
    }
}

/// The field of an alert that `error` is about.
fn alert_field_of(error: &DocumentError) -> &'static str {
    match error {
        DocumentError::Version(_) => "version",
        DocumentError::NoTitle => "title",
        _ => WHOLE,
    }
}
