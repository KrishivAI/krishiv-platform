// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! What a session may do, by its mode: the groups it acts with, and the class and words of each refusal.

use krishiv_platform_engine_client::SessionMode;
use krishiv_platform_engine_client::load::LoadStep;
use krishiv_platform_store::rights_session;
use uuid::Uuid;

/// The groups the calls of a statement that only reads act with. The engine binds a session to them, so they never change in a
/// row's life: they follow the row's mode ([`groups`]), not the person's teams. The member's configuration (`platformd` writes it)
/// allows the platform's principal to act for this group and maps it to the role `RUN` gives; what the person may read
/// is checked by name.
pub const STATEMENT_GROUPS: &[&str] = &["krishiv-platform-statements"];

/// The groups of a statement that may write, only ever with [`SessionMode::Write`], and of a table load's append.
pub const WRITE_GROUPS: &[&str] = &["krishiv-platform-writes"];

/// The groups of a session of `mode`.
#[must_use]
pub const fn groups(mode: SessionMode) -> &'static [&'static str] {
    match mode {
        SessionMode::Read | SessionMode::Load(LoadStep::Preview) => STATEMENT_GROUPS,
        SessionMode::Write | SessionMode::Load(LoadStep::Append) => WRITE_GROUPS,
    }
}

/// What the name of a session's rights group starts with.
pub const RIGHTS_GROUP: &str = "krishiv-platform-rights-";

/// The rights group of session `session`, from the mark in its id ([`rights_session`]). It gives nothing: the member's
/// configuration does not name it. It keeps what the engine kept for the principal under other rights from this
/// session. `None` for a session from before the marks, which goes on with the groups it was opened with.
#[must_use]
pub fn rights_group(session: Uuid) -> Option<String> {
    rights_session::mark(session).map(|mark| format!("{RIGHTS_GROUP}{mark}"))
}

/// Every group session `session` of `mode` acts with: those of [`groups`], then its `rights` group.
#[must_use]
pub fn session_groups(mode: SessionMode, rights: Option<&str>) -> Vec<&str> {
    groups(mode).iter().copied().chain(rights).collect()
}

/// The class of a statement the engine says failed and whose error it no longer has.
pub const ERROR_LOST: &str = "KRISHIV_STATEMENT_ERROR_LOST";
/// The engine's class of an operation that a cancel ended.
pub(super) const OPERATION_CANCELED: &str = "OPERATION_CANCELED";

/// The class of a statement refused because its session only reads (the engine's
/// `KRISHIV_MCP_STATEMENT_NOT_ALLOWED`, whose name and text are not for a person here).
pub const READ_ONLY: &str = "KRISHIV_STATEMENT_READ_ONLY";

/// What a [`READ_ONLY`] refusal says.
pub const READ_ONLY_MESSAGE: &str = "This statement ran in a session that only reads tables by name. Reading a file \
     path, writing, creating or dropping objects, SET and temporary views are refused. Writing needs a request \
     without `read_only`, the role operator or admin in the workspace, the scope write when a token is used, and a \
     compute whose engine takes writes: restart a compute that was started before the last upgrade. Each statement \
     runs in a session of its own, so a setting or a temporary view would not last to the next statement.";

/// The class of a statement refused because its session, which may write, names every table (the engine's
/// `KRISHIV_SESSION_MODE_NOT_ALLOWED`, whose text names the engine's header).
pub const NOT_BY_NAME: &str = "KRISHIV_STATEMENT_NOT_ALLOWED";

/// What a [`NOT_BY_NAME`] refusal says.
pub const NOT_BY_NAME_MESSAGE: &str = "A statement reads and writes tables by name. A file path, a LOCATION, client \
     code, SET and temporary views are refused. Each statement runs in a session of its own, so a setting or a \
     temporary view would not last to the next statement.";

/// What a statement is told that the engine refused a place in its own files, such as a table created outside the
/// workspace's catalogs: the engine's text names the server's folder and the principal's id.
pub const NO_PATH_GRANT_MESSAGE: &str = "This statement reads or writes outside the workspace's catalogs, where nobody \
     has a right. Name the table with its catalog and schema: catalog.schema.table.";

/// What the refusal of a request's `catalog` with a `schema` says: the engine sets them with a `USE`, which it does
/// not support of a namespace in a declared catalog, as every workspace catalog is.
pub(super) const POSITION_MESSAGE: &str = "In this release a statement cannot start in a schema of a workspace catalog. Leave \
     out `schema`, and name each table with its schema: schema.table, or catalog.schema.table.";

/// What a [`READ_ONLY`] refusal of a request's `catalog` or `schema` says: the engine (0.3.2) refuses to set them in a
/// session that only reads.
pub const READ_ONLY_POSITION_MESSAGE: &str = "The compute's engine version takes no `catalog` or `schema` with a \
     statement. Leave both out, and name each table in full: catalog.schema.table.";

/// The class of a statement refused because its compute's engine does not confirm the session's mode.
pub const ENGINE_NOT_READ_ONLY: &str = "KRISHIV_COMPUTE_ENGINE_NOT_READ_ONLY";

/// What an [`ENGINE_NOT_READ_ONLY`] refusal says.
pub const ENGINE_NOT_READ_ONLY_MESSAGE: &str = "The compute's engine did not confirm the limits this \
     statement's session needs (it only reads, or it names every table), so the statement was refused. Whoever runs \
     this Krishiv installation must upgrade its engine.";
