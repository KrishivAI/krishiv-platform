// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The kinds of object that a project can manage. Module crates do not depend on each other, so the crate that owns a
//! kind implements [`ProjectKind`], and `platformd` gives the implementations to the project deployments module.
//!
//! A plan asks each kind three things: is a declared resource right ([`ProjectKind::check`]), what is the object now
//! ([`ProjectKind::read`], [`ProjectKind::named`]), and which rights does a change need ([`ProjectKind::rights`]).
//! `check` and `read` answer the managed fields in one form, so an object deployed unchanged plans as no change.

use std::collections::BTreeMap;
use std::fmt;
use std::pin::Pin;

use krishiv_platform_store::TenantTx;
use krishiv_platform_types::{ApiError, FieldProblem};
use serde_json::Value;
use uuid::Uuid;

/// The future a [`ProjectKind`] answers with.
pub type KindFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ApiError>> + Send + 'a>>;

/// The managed fields of an object by name, in the one form its kind gives a declared and a stored object.
pub type ManagedFields = BTreeMap<String, Value>;

/// An object as its kind reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct KindObject {
    /// The managed version: it moves when a managed field moves, and only then.
    pub version: String,
    /// The managed fields.
    pub fields: ManagedFields,
}

/// What a change does to an object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindAction {
    /// Makes it.
    Create,
    /// Changes managed fields of it.
    Update,
    /// Removes it.
    Delete,
}

/// A right that a change needs, as [`HoldsCheck::holds`](crate::access::HoldsCheck::holds) takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeededRight {
    /// The verb.
    pub verb: &'static str,
    /// The kind of object it is held on.
    pub resource_kind: &'static str,
    /// The path parameters that name the object, the workspace's `ws` among them.
    pub params: Vec<(String, String)>,
}

/// One kind of object that a project can manage.
pub trait ProjectKind: Send + Sync + 'static {
    /// The kind as `managed_objects.object_kind` holds it, which is also the first part of an address.
    fn kind(&self) -> &'static str;

    /// Every problem of the declared resource `name` (the address without its kind), with each field written within
    /// `spec`; or its managed fields, in the form [`ProjectKind::read`] gives them.
    ///
    /// # Errors
    /// The problems, all at once.
    fn check(&self, name: &str, spec: &Value) -> Result<ManagedFields, Vec<FieldProblem>>;

    /// The object with `id` as it is now; `None` if it is gone.
    fn read<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, Option<KindObject>>;

    /// The id of the object that `name` names now, managed or not; `None` if the name is free.
    fn named<'a>(&'a self, tx: &'a mut TenantTx, name: &'a str) -> KindFuture<'a, Option<Uuid>>;

    /// The rights that `action` on the object `name` of the workspace `ws` needs from the person who plans it.
    fn rights(&self, ws: &str, action: KindAction, name: &str) -> Vec<NeededRight>;
}

impl fmt::Debug for dyn ProjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ProjectKind").field(&self.kind()).finish()
    }
}
