// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The kinds of object that a project can manage. Module crates do not depend on each other, so the crate that owns a
//! kind implements [`ProjectKind`], and `platformd` gives the implementations to the project deployments module.
//!
//! A plan asks each kind three things: is a declared resource right ([`ProjectKind::check`]), what is the object now
//! ([`ProjectKind::read`], [`ProjectKind::named`]), and which rights does a change need ([`ProjectKind::rights`]).
//! `check` and `read` answer the managed fields in one form, so an object deployed unchanged plans as no change.
//!
//! A deployment asks two more: make the change ([`ProjectKind::apply`]), and record who deployed an object that does
//! not change ([`ProjectKind::confirm`]).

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

/// One change that a deployment makes to an object, in the transaction of its resource.
#[derive(Debug, Clone, Copy)]
pub struct KindChange<'a> {
    /// What it does.
    pub action: KindAction,
    /// The object. For a create, the id chosen and stored before the first try, so a retry finds what an earlier try
    /// of the same deployment made and takes it.
    pub id: Uuid,
    /// The resource's name, the address without its kind.
    pub name: &'a str,
    /// The declared managed fields, as [`ProjectKind::check`] gave them; empty for a delete.
    pub fields: &'a ManagedFields,
    /// The managed version that the plan saw: the change is refused if the object moved since.
    pub seen: &'a str,
    /// Who deploys: a new object belongs to them, and every right is theirs.
    pub deployer: Uuid,
    /// Who the deployment's jobs run as; `None` is the deployer.
    pub run_as: Option<Uuid>,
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

    /// The object with `id` as `tx` sees it; `None` if it is gone. Only a read: it takes no lock and writes nothing,
    /// because `tx` may be a read-only transaction, which refuses both. Everything it answers comes from `tx`.
    fn read<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, Option<KindObject>>;

    /// The id of the object that `name` names now, managed or not; `None` if the name is free.
    fn named<'a>(&'a self, tx: &'a mut TenantTx, name: &'a str) -> KindFuture<'a, Option<Uuid>>;

    /// The rights that `action` on the object `name` of the workspace `ws` needs from the person who plans it.
    fn rights(&self, ws: &str, action: KindAction, name: &str) -> Vec<NeededRight>;

    /// Locks the row of the object `id` until `tx` ends; nothing for an object that is gone. A hand edit looks under
    /// that lock whether a project declares the object, so none runs between a read made after this and the commit.
    ///
    /// # Errors
    /// The store refused.
    fn lock<'a>(&'a self, tx: &'a mut TenantTx, id: Uuid) -> KindFuture<'a, ()>;

    /// Makes `change` in `tx`, against the managed version the plan saw, and answers the object as it is after it
    /// (`None` after a delete). Safe to repeat: a create whose object exists with the chosen id takes it, and a delete
    /// of an object that is gone does nothing.
    ///
    /// Takes the object's row lock (see [`ProjectKind::lock`]) before it compares the version.
    ///
    /// The loop has checked only the deployer's rights of [`ProjectKind::rights`]. A kind that stores `change.run_as`
    /// checks here that the deployer holds `USE` on it, and a kind whose object reads another one (a saved query, a
    /// table) checks here that the deployer may still read it.
    ///
    /// # Errors
    /// `409` if the object moved since the plan; the kind's own refusal otherwise.
    fn apply<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        change: KindChange<'a>,
    ) -> KindFuture<'a, Option<KindObject>>;

    /// For the object `id` that a deployment does not change: records `deployer` as who deployed it last, with the
    /// deployment's `run_as`. Most kinds keep nothing of that, which is the default.
    ///
    /// # Errors
    /// The kind's refusal.
    fn confirm<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        id: Uuid,
        deployer: Uuid,
        run_as: Option<Uuid>,
    ) -> KindFuture<'a, ()> {
        let _ = (tx, id, deployer, run_as);
        Box::pin(async { Ok(()) })
    }
}

impl fmt::Debug for dyn ProjectKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("ProjectKind").field(&self.kind()).finish()
    }
}
