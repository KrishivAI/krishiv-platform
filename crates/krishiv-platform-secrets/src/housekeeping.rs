// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One pass of the rotations: organization keys move to the current root key, keys past their age are replaced, data
//! keys move off the replaced ones, and those nothing names any more retire.
//!
//! A failure of one organization or workspace stops only that one: the pass goes on and reports it. Every step is
//! its own transaction, so a pass may be dropped at any point and the next one carries on.

use std::collections::{BTreeMap, BTreeSet};

use krishiv_platform_ext::{RootKey, RootKeyRef};
use uuid::Uuid;

use crate::aad::SecretRow;
use crate::error::{Level, SecretError};
use crate::keys::{self, Secrets};
use crate::store::{self, version_of};

/// An active organization key is replaced once it is this old.
pub const KEY_AGE_DAYS: i32 = 90;

/// The data keys one rewrap transaction moves.
const BATCH: u16 = 500;

/// The rotations of an install across passes: what was already reported, so an hourly pass says it once. It is kept in
/// memory only, so a restarted process says it again.
#[derive(Debug, Default)]
pub struct Rotations {
    /// The workspaces whose batch changed other rows than it read in the pass before.
    mismatched: BTreeSet<(Uuid, Uuid)>,
    /// The secret versions left under a replaced key because their data key does not open.
    unreadable: BTreeMap<Under, BTreeSet<(Uuid, i64)>>,
    /// The organization key versions their root did not open.
    unopened: BTreeSet<(Uuid, i32)>,
    /// The old root keys reported as done.
    done: Vec<RootKeyRef>,
}

/// Where data keys are moved from: organization, workspace and organization key version.
type Under = (Uuid, Uuid, i32);

/// What a pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// Organization keys wrapped by the current root key instead of an old one.
    pub root_moved: usize,
    /// Old root keys no organization key is under any more, each reported once: their files may go.
    pub roots_done: Vec<RootKeyRef>,
    /// Organization keys replaced for their age.
    pub replaced: usize,
    /// Data keys moved to an active organization key.
    pub data_keys_moved: usize,
    /// Secret versions left under a replaced key because their data key does not open. The key stays for them.
    pub left_behind: usize,
    /// Replaced organization keys whose bytes are gone.
    pub retired: usize,
    /// What failed; the next pass tries it again.
    pub failures: Vec<Failure>,
}

/// One step of a pass that failed.
#[derive(Debug)]
pub struct Failure {
    /// The organization, `None` when a list of them could not be read.
    pub organization: Option<Uuid>,
    /// The workspace whose data keys were being moved.
    pub workspace: Option<Uuid>,
    /// The organization key version the step was about.
    pub from: Option<i32>,
    /// The version the data keys were moving to, when it could be read.
    pub to: Option<i32>,
    /// A batch of this workspace changed other rows than it read in the pass before too. Once is a concurrent
    /// delete; twice in a row is an alert.
    pub repeated: bool,
    /// The secret versions of the workspace whose data key did not open; the error names the first new one.
    pub left: usize,
    /// Why.
    pub error: SecretError,
}

impl Failure {
    fn of(organization: Option<Uuid>, from: Option<i32>, error: SecretError) -> Self {
        Self {
            organization,
            workspace: None,
            from,
            to: None,
            repeated: false,
            left: 0,
            error,
        }
    }

    /// Whether somebody has to look: everything but a workspace's first mismatch.
    #[must_use]
    pub fn is_alert(&self) -> bool {
        self.repeated || !matches!(self.error, SecretError::RewrapMismatch { .. })
    }
}

impl Rotations {
    /// Runs one pass. `old` are the configured root keys that are not the current one.
    pub async fn pass<R: RootKey>(&mut self, secrets: &Secrets<R>, old: &[RootKeyRef]) -> Pass {
        let mut pass = Pass::default();
        for root in old {
            self.leave_root(secrets, root, &mut pass).await;
        }
        match secrets.keys_past(KEY_AGE_DAYS).await {
            Ok(keys) => {
                for (organization, version) in keys {
                    match secrets.rotate_from(organization, version).await {
                        Ok(replaced) => pass.replaced += usize::from(replaced),
                        Err(e) => {
                            let failure = Failure::of(Some(organization), Some(version), e);
                            pass.failures.push(failure);
                        }
                    }
                }
            }
            Err(e) => pass.failures.push(Failure::of(None, None, e)),
        }
        // After the replacements, so a key replaced now is emptied in the same pass.
        let mut mismatched = BTreeSet::new();
        match secrets.retiring_keys().await {
            Ok(keys) => {
                for (organization, version) in keys {
                    self.empty_key(secrets, (organization, version), &mut mismatched, &mut pass)
                        .await;
                }
                self.mismatched = mismatched;
            }
            Err(e) => pass.failures.push(Failure::of(None, None, e)),
        }
        pass
    }

    /// Moves every data key off a replaced organization key, then retires it when nothing is left under it.
    async fn empty_key<R: RootKey>(
        &mut self,
        secrets: &Secrets<R>,
        (organization, version): (Uuid, i32),
        mismatched: &mut BTreeSet<(Uuid, Uuid)>,
        pass: &mut Pass,
    ) {
        let failed = |e| Failure::of(Some(organization), Some(version), e);
        let workspaces = match secrets.workspaces_under(organization, version).await {
            Ok(found) => found,
            Err(e) => return pass.failures.push(failed(e)),
        };
        self.unreadable.retain(|(org, workspace, from), _| {
            (*org, *from) != (organization, version) || workspaces.contains(workspace)
        });
        for workspace in workspaces {
            let mut closed = false;
            let mut after = None;
            let mut left = BTreeSet::new();
            let mut whole = true;
            loop {
                match secrets
                    .rewrap_batch(organization, workspace, version, after, BATCH)
                    .await
                {
                    Ok(batch) => {
                        pass.data_keys_moved += batch.moved;
                        left.extend(batch.unreadable);
                        after = batch.last;
                        if after.is_none() {
                            break;
                        }
                    }
                    Err(e) => {
                        let mut failure = failed(e);
                        // The organization's key, not this workspace: every other workspace would fail the same.
                        closed = matches!(
                            failure.error,
                            SecretError::Unreadable {
                                level: Level::OrganizationKey,
                                ..
                            }
                        );
                        failure.workspace = (!closed).then_some(workspace);
                        if matches!(failure.error, SecretError::RewrapMismatch { .. }) {
                            failure.repeated = self.mismatched.contains(&(organization, workspace));
                            mismatched.insert((organization, workspace));
                            let active = secrets.active_version(organization).await;
                            failure.to = active.ok().flatten();
                        }
                        pass.failures.push(failure);
                        whole = false;
                        break;
                    }
                }
            }
            let under = (organization, workspace, version);
            self.leave_behind(secrets, under, left, whole, pass).await;
            if closed {
                break;
            }
        }
        // False while a row, or anything ever sealed, is under it.
        match secrets.retire_key(organization, version).await {
            Ok(retired) => pass.retired += usize::from(retired),
            Err(e) => pass.failures.push(failed(e)),
        }
    }

    /// Reports the secret versions of a workspace that stay under a replaced key, when one of them is new. `whole`:
    /// the pass read all of them, so the ones it did not see are gone.
    async fn leave_behind<R: RootKey>(
        &mut self,
        secrets: &Secrets<R>,
        under: Under,
        left: BTreeSet<(Uuid, i64)>,
        whole: bool,
        pass: &mut Pass,
    ) {
        let (organization, workspace, from) = under;
        let known = self.unreadable.entry(under).or_default();
        let mut first = None;
        for (secret, version) in left.difference(known) {
            let error = version_of(*version).map_or_else(
                |e| e,
                |version| {
                    let row = SecretRow {
                        organization,
                        workspace,
                        secret: *secret,
                        version,
                    };
                    store::unreadable(&row, Level::DataKey)
                },
            );
            first.get_or_insert(error);
        }
        pass.left_behind += left.len();
        if let Some(error) = first {
            let mut failure = Failure::of(Some(organization), Some(from), error);
            failure.workspace = Some(workspace);
            failure.left = left.len();
            failure.to = secrets.active_version(organization).await.ok().flatten();
            pass.failures.push(failure);
        }
        if whole {
            *known = left;
        } else {
            known.extend(left);
        }
        if known.is_empty() {
            self.unreadable.remove(&under);
        }
    }

    /// Wraps every organization key under `root` by the current one, then drops the check of `root`.
    async fn leave_root<R: RootKey>(
        &mut self,
        secrets: &Secrets<R>,
        root: &RootKeyRef,
        pass: &mut Pass,
    ) {
        let organizations = match secrets.organizations_under(root).await {
            Ok(found) => found,
            Err(e) => return pass.failures.push(Failure::of(None, None, e)),
        };
        for organization in organizations {
            match secrets.rewrap_organization_keys(organization).await {
                Ok(moves) => {
                    pass.root_moved += moves.moved;
                    self.unopened.retain(|(org, version)| {
                        *org != organization || moves.unreadable.contains(version)
                    });
                    for version in moves.unreadable {
                        if self.unopened.insert((organization, version)) {
                            let error = keys::unreadable(organization, version);
                            let failure = Failure::of(Some(organization), Some(version), error);
                            pass.failures.push(failure);
                        }
                    }
                }
                Err(e) => pass.failures.push(Failure::of(Some(organization), None, e)),
            }
        }
        match self.root_done(secrets, root).await {
            Ok(true) => pass.roots_done.push(root.clone()),
            Ok(false) => {}
            Err(e) => pass.failures.push(Failure::of(None, None, e)),
        }
    }

    /// Whether `root` wraps nothing any more and that is not reported yet. Its check may be long gone: the process
    /// that dropped it may have ended before its line was written.
    async fn root_done<R: RootKey>(
        &mut self,
        secrets: &Secrets<R>,
        root: &RootKeyRef,
    ) -> Result<bool, SecretError> {
        let dropped = secrets.forget_root(root).await?;
        if !dropped && !secrets.organizations_under(root).await?.is_empty() {
            self.done.retain(|done| done != root);
            return Ok(false);
        }
        if self.done.contains(root) {
            return Ok(false);
        }
        self.done.push(root.clone());
        Ok(true)
    }
}
