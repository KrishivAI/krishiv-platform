// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One pass of the rotations: organization keys move to the current root key, keys past their age are replaced, data
//! keys move off the replaced ones, and those nothing names any more retire.
//!
//! A failure of one organization or workspace stops only that one: the pass goes on and reports it. Every step is
//! its own transaction, so a pass may be dropped at any point and the next one carries on.

use std::collections::BTreeSet;

use krishiv_platform_ext::{RootKey, RootKeyRef};
use uuid::Uuid;

use crate::error::SecretError;
use crate::keys::Secrets;

/// An active organization key is replaced once it is this old.
pub const KEY_AGE_DAYS: i32 = 90;

/// The data keys one rewrap transaction moves.
const BATCH: u16 = 500;

/// The rotations of an install across passes: which workspaces failed in the pass before.
#[derive(Debug, Default)]
pub struct Rotations {
    mismatched: BTreeSet<(Uuid, Uuid)>,
}

/// What a pass did.
#[derive(Debug, Default)]
pub struct Pass {
    /// Organization keys wrapped by the current root key instead of an old one.
    pub root_moved: usize,
    /// Old root keys no organization key is under any more, whose check is dropped now: their files may go.
    pub roots_done: Vec<RootKeyRef>,
    /// Organization keys replaced for their age.
    pub replaced: usize,
    /// Data keys moved to an active organization key.
    pub data_keys_moved: usize,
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
            leave_root(secrets, root, &mut pass).await;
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
        &self,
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
        for workspace in workspaces {
            loop {
                match secrets
                    .rewrap_batch(organization, workspace, version, BATCH)
                    .await
                {
                    Ok(0) => break,
                    Ok(moved) => pass.data_keys_moved += moved,
                    Err(e) => {
                        let mut failure = failed(e);
                        failure.workspace = Some(workspace);
                        if matches!(failure.error, SecretError::RewrapMismatch { .. }) {
                            failure.repeated = self.mismatched.contains(&(organization, workspace));
                            mismatched.insert((organization, workspace));
                            let active = secrets.ensure_active(organization).await;
                            failure.to = active.ok().map(|key| key.version);
                        }
                        pass.failures.push(failure);
                        break;
                    }
                }
            }
        }
        // False while a row, or anything ever sealed, is under it.
        match secrets.retire_key(organization, version).await {
            Ok(retired) => pass.retired += usize::from(retired),
            Err(e) => pass.failures.push(failed(e)),
        }
    }
}

/// Wraps every organization key under `root` by the current one, then drops the check of `root`.
async fn leave_root<R: RootKey>(secrets: &Secrets<R>, root: &RootKeyRef, pass: &mut Pass) {
    let organizations = match secrets.organizations_under(root).await {
        Ok(found) => found,
        Err(e) => return pass.failures.push(Failure::of(None, None, e)),
    };
    for organization in organizations {
        match secrets.rewrap_organization_keys(organization).await {
            Ok(moved) => pass.root_moved += moved,
            Err(e) => pass.failures.push(Failure::of(Some(organization), None, e)),
        }
    }
    match secrets.forget_root(root).await {
        Ok(true) => pass.roots_done.push(root.clone()),
        Ok(false) => {}
        Err(e) => pass.failures.push(Failure::of(None, None, e)),
    }
}
