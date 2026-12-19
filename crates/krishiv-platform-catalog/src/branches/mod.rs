// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Zero-copy branches (platform 0.2 bundle C2; journeys J14 and J-DEV).
//!
//! A branch is a named, copy-on-write view of a workspace's managed Iceberg tables (scope `workspace`) or of one
//! table (scope `table`). One code path serves both: a table branch is a workspace branch whose scope holds one
//! table.
//!
//! - **Create is metadata only and constant in the data's size.** The create writes one `branches` row and, in the
//!   same transaction, one `branch_tables` row per table in scope with the table's `metadata_location` at that moment
//!   (`store::cut`, under a share lock of the `tables` rows, so no commit lands between): a consistent cut of the
//!   tables' data, no object-store call, no metadata file written. The done criterion (create under 5 s on a multi-GB table) holds whatever the size. The base
//!   snapshot's authority is that metadata file; the `commit_log` row of the same file is a shortcut, and without one
//!   the base is [`BranchBase::Unresolved`] until the file is read.
//! - **The table's ref is made on the branch's first write to it**, not at create: the commit through the branch
//!   (`view::translate`) adds `set-snapshot-ref` `krishiv-branch-<branch id>` at the base snapshot when the table
//!   has no such ref yet. Until then a read through the branch answers the base snapshot. Whether the ref exists is
//!   read from the table's stored metadata every time, never from a column.
//! - **Cost only on write.** A branch's commits add files under the table's own folder; files it shares with main are
//!   never rewritten. Storage growth equals the bytes written on the branch.
//! - **Discard**, asked or by `expires_at`, removes the branch's refs (one commit per table whose stored metadata has
//!   one) and then the rows. Snapshot expiry and the orphan pass reclaim what only the branch referenced.
//! - **A live branch pins** its head on each table it wrote and its base on each other table: the commit path refuses
//!   to remove those snapshots for every writer and plan (`iceberg::commit::hooks`, hook (g)), before it writes and
//!   again in the swap, where a branch cut meanwhile is seen.
//! - **What a client sees.** A branch is reached through its own warehouse, `<workspace>@<branch>/<catalog>`
//!   (`iceberg::address`). Through it every Iceberg client, the engine included, reads and writes the branch as the
//!   table's `main` (`view::as_main`), so `krishiv dev` needs no engine change: no `t.branch_<b>` selector, no ref
//!   DDL.
//!
//! The routes are in [`crate::api::branch_routes`], the sweep of branches past `expires_at` in [`expiry`].
//!
//! The branch warehouse is served by the catalog's own Iceberg routes (`crate::iceberg::routes`, `open_any`) over
//! `through`; a discarded branch's refs and rows are removed by [`cleanup`].

pub mod bases;
pub mod cleanup;
pub mod expiry;
pub mod store;
pub mod strays;
pub(crate) mod through;
pub(crate) mod trail;
pub mod view;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_types::has_id_form;
use uuid::Uuid;

use crate::api::trash_gate::Step;

/// The prefix of the Iceberg ref a branch makes on a table. Followed by the branch's id, so it never collides with a
/// ref a user names in SQL. The commit path refuses a user's ref under this prefix (`view::is_branch_ref`).
pub const REF_PREFIX: &str = "krishiv-branch-";

/// The longest branch name (name rule 1, the rule for every platform resource that is not a SQL object).
pub const NAME_MAX: usize = 63;

/// The names no branch takes, in lower case: `main`, the Iceberg branch every table already has, and name rule
/// 6's list with the catalog's two.
pub const RESERVED: &[&str] = &[
    "main",
    "system",
    "admin",
    "users",
    "default",
    "krishiv",
    "workspace",
    "me",
];

/// How long a branch lives when the create names no `expires_at`, in days.
pub const DEFAULT_LIFE_DAYS: u32 = 14;

/// The longest life a create may ask for, in days (also the table's `CHECK`). A branch pins snapshots, so none lives
/// for ever.
pub const MAX_LIFE_DAYS: u32 = 90;

/// The most live branches in one workspace; the next create is refused with `KRISHIV_TOO_MANY_BRANCHES`.
pub const MAX_LIVE_PER_WORKSPACE: u32 = 50;

/// A branch's name: name rule 1. 1 to 63 ASCII letters, digits, `-` and `_`, starting with a letter. So
/// `<workspace>@<branch>` is unambiguous (workspace names hold no `@`). Never the form of an id (rule 2), so
/// `/branches/{branch}` takes either; never a name of [`RESERVED`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BranchName(String);

/// Why a branch name is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BranchNameError {
    /// Empty, longer than [`NAME_MAX`], a character outside rule 1, or not starting with a letter.
    #[error("a branch name is 1 to 63 ASCII letters, digits, `-` and `_`, starting with a letter")]
    Invalid,
    /// The form of an id of any prefix (rule 2).
    #[error("a branch name cannot have the form of an id (letters, `_`, then 26 id characters)")]
    IdForm,
    /// A name of [`RESERVED`], in any case.
    #[error("the name is reserved and cannot name a branch")]
    Reserved,
}

impl BranchName {
    /// Checks a name against rules 1 and 2 and [`RESERVED`].
    ///
    /// # Errors
    /// [`BranchNameError`], naming the rule that refuses it.
    pub fn new(name: &str) -> Result<Self, BranchNameError> {
        let name = Self::stored(name)?;
        if has_id_form(name.as_str()) {
            return Err(BranchNameError::IdForm);
        }
        if RESERVED
            .iter()
            .any(|r| name.as_str().eq_ignore_ascii_case(r))
        {
            return Err(BranchNameError::Reserved);
        }
        Ok(name)
    }

    /// A name a branch may already have: rule 1 only, what the table's `CHECK` holds. A word that a later release
    /// reserves stays readable on the branches that have it.
    ///
    /// # Errors
    /// [`BranchNameError::Invalid`].
    pub fn stored(name: &str) -> Result<Self, BranchNameError> {
        let mut chars = name.chars();
        let first_is_letter = chars.next().is_some_and(|c| c.is_ascii_alphabetic());
        let rest_ok = name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !first_is_letter || !rest_ok || name.len() > NAME_MAX {
            return Err(BranchNameError::Invalid);
        }
        Ok(Self(name.to_owned()))
    }

    /// The name as given.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The key names compare by: the ASCII lower case (rule 1 names are ASCII, name rule 3).
    #[must_use]
    pub fn key(&self) -> String {
        self.0.to_ascii_lowercase()
    }
}

/// What a branch covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchScope {
    /// Every managed Iceberg table of the workspace that is live at the create. Needs `CREATE BRANCH` on the
    /// workspace.
    Workspace,
    /// One table. Needs `SELECT` on it.
    Table {
        /// The table's object id.
        table_id: Uuid,
    },
}

/// A branch's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchState {
    /// Readable and writable through its warehouse.
    Live,
    /// Discard asked, or `expires_at` passed: refused for reads and writes; housekeeping removes the tables' refs,
    /// then the rows, the branch's own row last.
    Discarding,
}

/// One branch (store table `branches`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    /// The branch's id; its ref on a table is [`ref_name`] of it.
    pub id: Uuid,
    /// The workspace.
    pub workspace_id: Uuid,
    /// The name, unique among the workspace's live branches by [`BranchName::key`].
    pub name: BranchName,
    /// What it covers.
    pub scope: BranchScope,
    /// Its life.
    pub state: BranchState,
    /// The principal that made it (the owner for access, J14).
    pub created_by: Uuid,
    /// When it was made.
    pub created_at: Timestamp,
    /// When it ends by itself.
    pub expires_at: Timestamp,
    /// For a table branch, where its table is now. `None` for a workspace branch.
    pub table: Option<BranchedTable>,
}

/// The table of a table branch: its path, live or in the trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchedTable {
    /// The names of its catalog, its schema and the table itself (the API's `table_name`).
    pub names: [String; 3],
    /// The same three as the access checks read them.
    pub path: Vec<Step>,
    /// The table, its schema and its catalog are live: none is in the trash.
    pub live: bool,
}

/// Why a create's `expires_at` is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a branch ends after its create and at most {MAX_LIFE_DAYS} days later")]
pub struct LifeError;

/// When a branch made at `now` ends: `asked`, or [`DEFAULT_LIFE_DAYS`] later. Both times count in whole microseconds,
/// as the store keeps them, so what passes here passes the table's `CHECK`.
///
/// # Errors
/// [`LifeError`]: `asked` is not after `now`, or more than [`MAX_LIFE_DAYS`] after it.
pub fn ends_at(now: Timestamp, asked: Option<Timestamp>) -> Result<Timestamp, LifeError> {
    let whole =
        |at: Timestamp| Timestamp::from_microsecond(at.as_microsecond()).map_err(|_| LifeError);
    let now = whole(now)?;
    let asked = asked.map(whole).transpose()?;
    let after = |days: u32| {
        now.checked_add(SignedDuration::from_hours(24 * i64::from(days)))
            .map_err(|_| LifeError)
    };
    match asked {
        None => after(DEFAULT_LIFE_DAYS),
        Some(at) if at > now && at <= after(MAX_LIFE_DAYS)? => Ok(at),
        Some(_) => Err(LifeError),
    }
}

/// The snapshot a branch was cut at on one table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchBase {
    /// The create found no `commit_log` row for the table's metadata file. It is read from that file on the first load
    /// or commit through the branch, or by housekeeping; until then every snapshot of the table is pinned.
    Unresolved,
    /// The table had no snapshot.
    Empty,
    /// `main`'s snapshot in the base file.
    At(i64),
}

/// One table of a branch (store table `branch_tables`): the base the create cut. Whether the branch has written the
/// table is not here: the table's stored metadata says it ([`ref_name`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchTable {
    /// The branch.
    pub branch_id: Uuid,
    /// The table's object id.
    pub table_id: Uuid,
    /// The table's metadata file at the create. Read only to resolve [`BranchBase::Unresolved`]; a load answers the
    /// table's current file with the branch's head. Kept from the metadata-file pass while the base is unresolved.
    pub base_metadata_location: String,
    /// The base snapshot.
    pub base: BranchBase,
}

/// The Iceberg ref a branch makes on each table it writes.
#[must_use]
pub fn ref_name(branch_id: Uuid) -> String {
    format!("{REF_PREFIX}{branch_id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_rule_1() {
        assert!(BranchName::new("dev").is_ok());
        assert!(BranchName::new("ci-run_42").is_ok());
        assert_eq!(BranchName::new(""), Err(BranchNameError::Invalid));
        assert_eq!(BranchName::new("1dev"), Err(BranchNameError::Invalid));
        assert_eq!(BranchName::new("dev@x"), Err(BranchNameError::Invalid));
        assert_eq!(BranchName::new("a/b"), Err(BranchNameError::Invalid));
        assert_eq!(BranchName::new("dév"), Err(BranchNameError::Invalid));
        assert_eq!(
            BranchName::new(&"a".repeat(NAME_MAX + 1)),
            Err(BranchNameError::Invalid)
        );
        assert!(BranchName::new(&"a".repeat(NAME_MAX)).is_ok());
    }

    #[test]
    fn reserved_names_are_refused_in_any_case() {
        for name in RESERVED {
            assert_eq!(BranchName::new(name), Err(BranchNameError::Reserved));
            let upper = name.to_ascii_uppercase();
            assert_eq!(BranchName::new(&upper), Err(BranchNameError::Reserved));
        }
        assert!(BranchName::new("main2").is_ok());
    }

    #[test]
    fn a_stored_name_is_read_whatever_is_reserved_since() {
        for name in RESERVED {
            assert_eq!(
                BranchName::stored(name).map(|n| n.key()),
                Ok((*name).to_owned())
            );
        }
        assert_eq!(BranchName::stored("1dev"), Err(BranchNameError::Invalid));
    }

    #[test]
    fn a_name_never_has_the_form_of_an_id() {
        let body = "0".repeat(26);
        for prefix in ["br", "tbl", "later"] {
            let name = format!("{prefix}_{body}");
            assert_eq!(BranchName::new(&name), Err(BranchNameError::IdForm));
        }
        assert!(BranchName::new(&format!("br_{}", "0".repeat(25))).is_ok());
        assert!(BranchName::new(&format!("br-{body}")).is_ok());
    }

    #[test]
    fn keys_compare_by_ascii_case() {
        let a = BranchName::new("Dev").ok().map(|n| n.key());
        let b = BranchName::new("dev").ok().map(|n| n.key());
        assert_eq!(a, b);
    }

    #[test]
    fn a_life_is_14_days_by_default_and_90_at_most() -> Result<(), jiff::Error> {
        let now: Timestamp = "2026-12-13T20:00:00Z".parse()?;
        let at = |text: &str| text.parse::<Timestamp>();
        assert_eq!(ends_at(now, None), Ok(at("2026-12-27T20:00:00Z")?));
        let last = at("2027-03-13T20:00:00Z")?;
        assert_eq!(ends_at(now, Some(last)), Ok(last));
        // Less than a microsecond after the create is the create's own time in the store.
        let close = at("2026-12-13T20:00:00.0000009Z")?;
        for refused in [
            now,
            close,
            at("2026-12-13T19:59:59Z")?,
            at("2027-03-13T20:00:01Z")?,
        ] {
            assert_eq!(ends_at(now, Some(refused)), Err(LifeError));
        }
        Ok(())
    }

    #[test]
    fn the_ref_carries_the_branch_id() {
        let id = Uuid::nil();
        assert_eq!(
            ref_name(id),
            "krishiv-branch-00000000-0000-0000-0000-000000000000"
        );
    }
}
