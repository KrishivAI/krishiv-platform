// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Who loses stored bytes when a workspace or a principal is at its limit.
//!
//! Pure: the caller reads a [`Storage`] under the lock of `project_storage`, asks for room and writes the
//! [`Removed`] in the same transaction. A refusal means that nothing is removed at all.
//!
//! The two limits work differently. A principal's limit counts charges: each upload, plan and deployment in full,
//! also when the same bytes are stored already, so that the number never shows what others uploaded. The
//! workspace's limit counts each stored hash once, so room there is made hash by hash: taking one holder of bytes
//! that others hold too would take something and free nothing.

use std::collections::{BTreeMap, BTreeSet};

use uuid::Uuid;

/// The SHA-256 of a stored tar or of a stored set of resolved resources.
pub type Hash = [u8; 32];

/// The bytes that may be charged to one principal.
pub const PRINCIPAL_BYTES: u64 = 512 * 1024 * 1024;
/// The bytes a workspace may store.
pub const WORKSPACE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// An uploaded bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    /// Who uploaded it and is charged for it.
    pub principal: Uuid,
    /// The tar.
    pub hash: Hash,
    /// When, in microseconds.
    pub at: i64,
    /// Less than 10 minutes old. It counts as named by a plan, since its plan is probably on the way.
    pub fresh: bool,
}

/// A live plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// Who made it, and is charged for its resolved set.
    pub principal: Uuid,
    /// The tar it names. Its maker's upload holds that one.
    pub bundle: Hash,
    /// The resolved set, which it holds.
    pub resolved: Hash,
    /// When, in microseconds.
    pub at: i64,
    /// The deployment a rollback plan goes back to. Such a plan holds nothing and is charged nothing.
    pub back_to: Option<Uuid>,
}

/// What a deployment has of its tar and its resolved set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keeps {
    /// It holds both, and its deployer is charged for both.
    Held,
    /// It gave up its charge: it has them as long as something else holds them, or it is protected.
    Uncharged,
}

/// A deployment that still has its resources. One that lost them is not part of [`Storage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// Who deployed, and is charged.
    pub principal: Uuid,
    /// The tar.
    pub bundle: Hash,
    /// The resolved set.
    pub resolved: Hash,
    /// When, in microseconds.
    pub at: i64,
    /// Whether it holds them itself.
    pub keeps: Keeps,
    /// The current deployment or the default rollback of its target, or one that could become it.
    pub protected: bool,
}

impl Deployment {
    fn needs(&self, hash: &Hash) -> bool {
        self.bundle == *hash || self.resolved == *hash
    }
}

/// Everything a workspace stores, and what holds it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Storage {
    /// Each stored hash with its size.
    pub blobs: BTreeMap<Hash, u64>,
    /// The uploads by id.
    pub uploads: BTreeMap<Uuid, Upload>,
    /// The live plans by id.
    pub plans: BTreeMap<Uuid, Plan>,
    /// The deployments with their resources, by id.
    pub deployments: BTreeMap<Uuid, Deployment>,
}

/// The limits, as parameters so that a test needs no gigabytes.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The bytes charged to one principal.
    pub principal: u64,
    /// The bytes stored in the workspace.
    pub workspace: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            principal: PRINCIPAL_BYTES,
            workspace: WORKSPACE_BYTES,
        }
    }
}

/// What a request is about to store.
#[derive(Debug, Clone)]
pub struct Want {
    /// Who will be charged.
    pub principal: Uuid,
    /// What they will be charged more than now. A deployment counts less its plan's charge, if that is theirs.
    pub charge: u64,
    /// Whether the principal's own limit counts. It does not for a rollback.
    pub own_limit: bool,
    /// The bytes that will be stored, with their sizes. One that is stored already needs no room.
    pub store: BTreeMap<Hash, u64>,
    /// What the request names besides: never taken to make room for it.
    pub names: BTreeSet<Hash>,
    /// An upload that goes first in any case, with its plans: the oldest, at the limit of their number.
    pub instead_of: Option<Uuid>,
}

/// What has to go, for the caller to write.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Removed {
    /// Hashes that are no longer stored.
    pub blobs: BTreeSet<Hash>,
    /// Upload rows.
    pub uploads: BTreeSet<Uuid>,
    /// Plans.
    pub plans: BTreeSet<Uuid>,
    /// Deployments that gave up their charge and still have their resources.
    pub uncharged: BTreeSet<Uuid>,
    /// Deployments that lost their resources, for good. Each needs its audit record.
    pub lost: BTreeSet<Uuid>,
}

/// Which limit has no room left that may be taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Full {
    /// The principal's own.
    Principal,
    /// The workspace's.
    Workspace,
}

/// How strongly a hash is held. The weakest goes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    /// Only by uploads that no plan names.
    Unused,
    /// By a live plan, or by a fresh upload, and by no deployment.
    Planned,
    /// By a deployment.
    Deployed,
}

/// The newest of the strongest holders of a hash.
#[derive(Debug, Clone, Copy)]
struct Holder {
    held: Held,
    at: i64,
    principal: Uuid,
}

impl Holder {
    /// Keeps the stronger of two, and the newer of two that are equally strong.
    fn or(self, other: Option<Self>) -> Self {
        match other {
            Some(o) if (o.held, o.at, o.principal) > (self.held, self.at, self.principal) => o,
            _ => self,
        }
    }
}

/// Something of a principal's own that can give up its charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Own {
    Upload(Uuid),
    Plan(Uuid),
    Deployment(Uuid),
}

/// Makes room for `want`, and changes `storage` to what is left.
///
/// Bytes that nothing holds and nothing protects go first, also when there is room.
///
/// # Errors
/// [`Full`] if what may be taken is not enough. `storage` is then as it was.
pub fn make_room(storage: &mut Storage, want: &Want, limits: Limits) -> Result<Removed, Full> {
    let names = want
        .names
        .iter()
        .chain(want.store.keys())
        .copied()
        .collect();
    let mut room = Room {
        storage: storage.clone(),
        names,
        removed: Removed::default(),
    };
    if let Some(upload) = want.instead_of {
        room.drop_upload(upload);
    }
    if want.own_limit {
        room.of_principal(want, limits.principal)?;
    }
    room.sweep();
    room.of_workspace(want, limits.workspace)?;
    let Room {
        storage: left,
        mut removed,
        ..
    } = room;
    // One that gave up its charge first and lost its bytes later is only lost.
    removed.uncharged = &removed.uncharged - &removed.lost;
    *storage = left;
    Ok(removed)
}

struct Room {
    storage: Storage,
    /// What the request names or stores: never taken for it.
    names: BTreeSet<Hash>,
    removed: Removed,
}

impl Room {
    /// Hashes that may not be taken: what the request names, and what a protected deployment needs.
    fn protected(&self) -> BTreeSet<Hash> {
        let mut hashes = self.names.clone();
        for d in self.storage.deployments.values().filter(|d| d.protected) {
            hashes.extend([d.bundle, d.resolved]);
        }
        hashes
    }

    /// The holder of each held hash.
    fn holders(&self) -> BTreeMap<Hash, Holder> {
        let mut holders: BTreeMap<Hash, Holder> = BTreeMap::new();
        let mut add = |hash: Hash, held: Held, at: i64, principal: Uuid| {
            let one = Holder {
                held,
                at,
                principal,
            };
            let strongest = one.or(holders.get(&hash).copied());
            holders.insert(hash, strongest);
        };
        for u in self.storage.uploads.values() {
            let held = if u.fresh { Held::Planned } else { Held::Unused };
            add(u.hash, held, u.at, u.principal);
        }
        for p in self.storage.plans.values().filter(|p| p.back_to.is_none()) {
            add(p.bundle, Held::Planned, p.at, p.principal);
            add(p.resolved, Held::Planned, p.at, p.principal);
        }
        for d in self.storage.deployments.values() {
            if d.keeps == Keeps::Held {
                add(d.bundle, Held::Deployed, d.at, d.principal);
                add(d.resolved, Held::Deployed, d.at, d.principal);
            }
        }
        holders
    }

    /// Removes the bytes that nothing holds and nothing protects, until there are none.
    fn sweep(&mut self) {
        let protected = self.protected();
        loop {
            let holders = self.holders();
            let loose: Vec<Hash> = self
                .storage
                .blobs
                .keys()
                .filter(|h| !holders.contains_key(*h) && !protected.contains(*h))
                .copied()
                .collect();
            if loose.is_empty() {
                return;
            }
            for hash in loose {
                self.take(hash);
            }
        }
    }

    /// Takes one hash, and everything that needs it. What these held besides is for [`Self::sweep`].
    fn take(&mut self, hash: Hash) {
        self.storage.blobs.remove(&hash);
        self.removed.blobs.insert(hash);
        let removed = &mut self.removed;
        self.storage.uploads.retain(|id, u| {
            let keep = u.hash != hash;
            if !keep {
                removed.uploads.insert(*id);
            }
            keep
        });
        self.storage.deployments.retain(|id, d| {
            let keep = !d.needs(&hash);
            if !keep {
                removed.lost.insert(*id);
            }
            keep
        });
        let deployments = &self.storage.deployments;
        self.storage.plans.retain(|id, p| {
            let keep = p.bundle != hash
                && p.resolved != hash
                && p.back_to.is_none_or(|d| deployments.contains_key(&d));
            if !keep {
                removed.plans.insert(*id);
            }
            keep
        });
    }

    fn size(&self, hash: &Hash) -> u64 {
        self.storage.blobs.get(hash).copied().unwrap_or(0)
    }

    /// What `principal` is charged now.
    fn charged(&self, principal: Uuid) -> u64 {
        let uploads = self.storage.uploads.values();
        let plans = self.storage.plans.values();
        let deployments = self.storage.deployments.values();
        uploads
            .filter(|u| u.principal == principal)
            .map(|u| self.size(&u.hash))
            .chain(
                plans
                    .filter(|p| p.principal == principal && p.back_to.is_none())
                    .map(|p| self.size(&p.resolved)),
            )
            .chain(
                deployments
                    .filter(|d| d.principal == principal && d.keeps == Keeps::Held)
                    .map(|d| self.size(&d.bundle) + self.size(&d.resolved)),
            )
            .sum()
    }

    /// Removes an upload, with the plans that its uploader made from it.
    fn drop_upload(&mut self, id: Uuid) {
        let Some(upload) = self.storage.uploads.remove(&id) else {
            return;
        };
        let removed = &mut self.removed;
        removed.uploads.insert(id);
        self.storage.plans.retain(|plan, p| {
            let keep =
                p.back_to.is_some() || p.principal != upload.principal || p.bundle != upload.hash;
            if !keep {
                removed.plans.insert(*plan);
            }
            keep
        });
    }

    /// Takes the principal's own things until the charge fits, the least used and then the oldest first.
    fn of_principal(&mut self, want: &Want, limit: u64) -> Result<(), Full> {
        while self.charged(want.principal) + want.charge > limit {
            let own = self.weakest_own(want.principal).ok_or(Full::Principal)?;
            match own {
                Own::Upload(id) => self.drop_upload(id),
                Own::Plan(id) => {
                    self.storage.plans.remove(&id);
                    self.removed.plans.insert(id);
                }
                Own::Deployment(id) => {
                    if let Some(d) = self.storage.deployments.get_mut(&id) {
                        d.keeps = Keeps::Uncharged;
                    }
                    self.removed.uncharged.insert(id);
                }
            }
        }
        Ok(())
    }

    fn weakest_own(&self, principal: Uuid) -> Option<Own> {
        let named: BTreeSet<Hash> = self
            .storage
            .plans
            .values()
            .filter(|p| p.principal == principal && p.back_to.is_none())
            .map(|p| p.bundle)
            .collect();
        let uploads = self
            .storage
            .uploads
            .iter()
            .filter(|(_, u)| u.principal == principal && !self.names.contains(&u.hash))
            .map(|(id, u)| {
                let held = if u.fresh || named.contains(&u.hash) {
                    Held::Planned
                } else {
                    Held::Unused
                };
                (held, u.at, Own::Upload(*id))
            });
        // A plan that the request deploys is named by its resolved set.
        let plans = self
            .storage
            .plans
            .iter()
            .filter(|(_, p)| {
                p.principal == principal && p.back_to.is_none() && !self.names.contains(&p.resolved)
            })
            .map(|(id, p)| (Held::Planned, p.at, Own::Plan(*id)));
        let deployments = self
            .storage
            .deployments
            .iter()
            .filter(|(_, d)| d.principal == principal && d.keeps == Keeps::Held && !d.protected)
            .map(|(id, d)| (Held::Deployed, d.at, Own::Deployment(*id)));
        uploads
            .chain(plans)
            .chain(deployments)
            .min()
            .map(|(_, _, own)| own)
    }

    /// Takes hashes until the new bytes fit.
    fn of_workspace(&mut self, want: &Want, limit: u64) -> Result<(), Full> {
        loop {
            let new: u64 = want
                .store
                .iter()
                .filter(|(hash, _)| !self.storage.blobs.contains_key(*hash))
                .map(|(_, size)| size)
                .sum();
            if self.storage.blobs.values().sum::<u64>() + new <= limit {
                return Ok(());
            }
            let hash = self.weakest_hash().ok_or(Full::Workspace)?;
            self.take(hash);
            self.sweep();
        }
    }

    /// The hash to take next: the weakest held. Unused and planned ones go from the principal who has the most of
    /// them, deployed ones by age alone.
    fn weakest_hash(&self) -> Option<Hash> {
        let protected = self.protected();
        let open: Vec<(Hash, Holder)> = self
            .holders()
            .into_iter()
            .filter(|(hash, _)| !protected.contains(hash) && self.storage.blobs.contains_key(hash))
            .collect();
        let held = open.iter().map(|(_, h)| h.held).min()?;
        let mut candidates: Vec<(Hash, Holder)> =
            open.into_iter().filter(|(_, h)| h.held == held).collect();
        if held != Held::Deployed {
            let mut bytes: BTreeMap<Uuid, u64> = BTreeMap::new();
            for (hash, holder) in &candidates {
                *bytes.entry(holder.principal).or_default() += self.size(hash);
            }
            let (most, _) = bytes.into_iter().max_by_key(|(_, size)| *size)?;
            candidates.retain(|(_, h)| h.principal == most);
        }
        candidates
            .into_iter()
            .min_by_key(|(hash, h)| (h.at, *hash))
            .map(|(hash, _)| hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANN: Uuid = Uuid::from_u128(1);
    const BOB: Uuid = Uuid::from_u128(2);

    const ROOMY: u64 = 1_000_000;

    fn h(n: u8) -> Hash {
        [n; 32]
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn limits(principal: u64, workspace: u64) -> Limits {
        Limits {
            principal,
            workspace,
        }
    }

    impl Storage {
        fn blob(mut self, n: u8, size: u64) -> Self {
            self.blobs.insert(h(n), size);
            self
        }

        fn upload(mut self, key: u128, principal: Uuid, n: u8, at: i64) -> Self {
            let upload = Upload {
                principal,
                hash: h(n),
                at,
                fresh: false,
            };
            self.uploads.insert(id(key), upload);
            self
        }

        fn fresh(mut self, key: u128) -> Self {
            if let Some(u) = self.uploads.get_mut(&id(key)) {
                u.fresh = true;
            }
            self
        }

        fn plan(
            mut self,
            key: u128,
            principal: Uuid,
            (bundle, resolved): (u8, u8),
            at: i64,
        ) -> Self {
            let plan = Plan {
                principal,
                bundle: h(bundle),
                resolved: h(resolved),
                at,
                back_to: None,
            };
            self.plans.insert(id(key), plan);
            self
        }

        fn back_to(mut self, key: u128, deployment: u128) -> Self {
            if let Some(p) = self.plans.get_mut(&id(key)) {
                p.back_to = Some(id(deployment));
            }
            self
        }

        fn deployment(
            mut self,
            key: u128,
            principal: Uuid,
            (bundle, resolved): (u8, u8),
            at: i64,
        ) -> Self {
            let deployment = Deployment {
                principal,
                bundle: h(bundle),
                resolved: h(resolved),
                at,
                keeps: Keeps::Held,
                protected: false,
            };
            self.deployments.insert(id(key), deployment);
            self
        }

        fn protect(mut self, key: u128) -> Self {
            if let Some(d) = self.deployments.get_mut(&id(key)) {
                d.protected = true;
            }
            self
        }

        fn uncharged(mut self, key: u128) -> Self {
            if let Some(d) = self.deployments.get_mut(&id(key)) {
                d.keeps = Keeps::Uncharged;
            }
            self
        }
    }

    /// An upload by Ann of a new tar, number 99.
    fn upload_of(size: u64) -> Want {
        Want {
            principal: ANN,
            charge: size,
            own_limit: true,
            store: BTreeMap::from([(h(99), size)]),
            names: BTreeSet::new(),
            instead_of: None,
        }
    }

    fn hashes(of: &[u8]) -> BTreeSet<Hash> {
        of.iter().copied().map(h).collect()
    }

    fn ids(of: &[u128]) -> BTreeSet<Uuid> {
        of.iter().copied().map(id).collect()
    }

    #[test]
    fn with_room_nothing_held_goes() {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .upload(1, ANN, 1, 1)
            .deployment(2, BOB, (2, 3), 1);
        let before = s.clone();
        let removed = make_room(&mut s, &upload_of(10), Limits::default());
        assert_eq!(removed, Ok(Removed::default()));
        assert_eq!(s, before);
    }

    #[test]
    fn bytes_that_nothing_holds_go_first_and_take_their_deployment_along() -> Result<(), Full> {
        // The uncharged deployment needs 1, which nothing holds, and 2, which an upload holds.
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .deployment(1, BOB, (2, 1), 1)
            .uncharged(1)
            .upload(2, ANN, 2, 1);
        let removed = make_room(&mut s, &upload_of(1), Limits::default())?;
        assert_eq!(removed.blobs, hashes(&[1]));
        assert_eq!(removed.lost, ids(&[1]));
        assert!(removed.uncharged.is_empty() && removed.uploads.is_empty());
        Ok(())
    }

    #[test]
    fn protected_bytes_stay_although_nothing_holds_them() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .deployment(1, BOB, (1, 2), 1)
            .uncharged(1)
            .protect(1);
        assert_eq!(
            make_room(&mut s, &upload_of(1), Limits::default()),
            Ok(Removed::default())
        );
        // The protection ends: the next request removes them.
        if let Some(d) = s.deployments.get_mut(&id(1)) {
            d.protected = false;
        }
        let removed = make_room(&mut s, &upload_of(1), Limits::default())?;
        assert_eq!(removed.blobs, hashes(&[1, 2]));
        assert_eq!(removed.lost, ids(&[1]));
        Ok(())
    }

    #[test]
    fn a_full_workspace_loses_unused_bundles_before_deployments() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .deployment(1, BOB, (1, 2), 1)
            .upload(2, ANN, 3, 50);
        let removed = make_room(&mut s, &upload_of(10), limits(ROOMY, 30))?;
        assert_eq!(removed.uploads, ids(&[2]));
        assert!(removed.lost.is_empty());
        Ok(())
    }

    #[test]
    fn the_principal_with_the_most_unused_bytes_loses_first_and_their_oldest() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .upload(1, ANN, 1, 1)
            .upload(2, BOB, 2, 3)
            .upload(3, BOB, 3, 2);
        let removed = make_room(&mut s, &upload_of(10), limits(ROOMY, 30))?;
        assert_eq!(removed.uploads, ids(&[3]));
        Ok(())
    }

    #[test]
    fn a_fresh_bundle_stays_while_an_old_unused_one_goes() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 20)
            .blob(2, 10)
            .upload(1, BOB, 1, 100)
            .fresh(1)
            .upload(2, ANN, 2, 1);
        let removed = make_room(&mut s, &upload_of(10), limits(ROOMY, 30))?;
        assert_eq!(removed.uploads, ids(&[2]));
        Ok(())
    }

    #[test]
    fn a_shared_hash_goes_once_and_only_by_its_newest_deployment() -> Result<(), Full> {
        // One version with one set of resources on an old and on a new deployment.
        let base = Storage::default()
            .blob(1, 10)
            .blob(2, 1)
            .blob(4, 10)
            .blob(5, 1)
            .deployment(1, ANN, (1, 2), 1)
            .deployment(2, BOB, (1, 2), 9)
            .deployment(3, BOB, (4, 5), 5);

        // Taking the oldest would free nothing: room comes from bytes that really go, protected or not.
        for mut s in [base.clone(), base.clone().protect(2)] {
            let removed = make_room(&mut s, &upload_of(10), limits(ROOMY, 23))?;
            assert_eq!(removed.blobs, hashes(&[4, 5]));
            assert_eq!(removed.lost, ids(&[3]));
        }

        // When the shared bytes do go, both deployments lose their resources.
        let mut s = base;
        let removed = make_room(&mut s, &upload_of(22), limits(ROOMY, 22))?;
        assert_eq!(removed.blobs, hashes(&[1, 2, 4, 5]));
        assert_eq!(removed.lost, ids(&[1, 2, 3]));
        Ok(())
    }

    #[test]
    fn a_deployment_that_loses_one_hash_lets_the_other_go() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 5)
            .deployment(1, BOB, (1, 2), 1)
            .plan(7, BOB, (1, 2), 2)
            .back_to(7, 1);
        let removed = make_room(&mut s, &upload_of(1), limits(ROOMY, 15))?;
        assert_eq!(removed.blobs, hashes(&[1, 2]));
        assert_eq!(removed.lost, ids(&[1]));
        // The plan to go back to it goes as well.
        assert_eq!(removed.plans, ids(&[7]));
        assert_eq!(s, Storage::default());
        Ok(())
    }

    #[test]
    fn what_a_request_names_is_not_taken_for_it() -> Result<(), Full> {
        // Upload, then plan, in a full workspace: the plan's own bundle is the only unused one.
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .upload(1, ANN, 1, 1)
            .deployment(2, BOB, (2, 3), 1);
        let want = Want {
            names: hashes(&[1]),
            ..upload_of(5)
        };
        let removed = make_room(&mut s, &want, limits(ROOMY, 30))?;
        assert!(s.uploads.contains_key(&id(1)));
        assert_eq!(removed.lost, ids(&[2]));
        Ok(())
    }

    #[test]
    fn a_refusal_removes_nothing() {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 5)
            .deployment(1, BOB, (1, 2), 1)
            .protect(1)
            .upload(2, ANN, 3, 1);
        let before = s.clone();
        let workspace = make_room(&mut s, &upload_of(10), limits(ROOMY, 25));
        assert_eq!(workspace, Err(Full::Workspace));
        let principal = make_room(&mut s, &upload_of(10), limits(9, ROOMY));
        assert_eq!(principal, Err(Full::Principal));
        assert_eq!(s, before);
    }

    #[test]
    fn the_same_files_are_charged_to_both_who_uploaded_them() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .upload(1, ANN, 1, 1)
            .upload(2, BOB, 1, 1);
        // Ann is at her limit: her row goes, Bob's and the bytes stay.
        let removed = make_room(&mut s, &upload_of(10), limits(10, ROOMY))?;
        assert_eq!(removed.uploads, ids(&[1]));
        assert!(removed.blobs.is_empty());
        Ok(())
    }

    #[test]
    fn a_principal_at_the_limit_loses_only_their_own_weakest_first() -> Result<(), Full> {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .blob(4, 10)
            .blob(5, 10)
            .deployment(1, ANN, (1, 2), 1)
            .upload(2, ANN, 3, 5)
            .plan(3, ANN, (3, 4), 6)
            .upload(4, BOB, 5, 1);
        // 40 charged. The upload is named by the plan, so both are equal in strength and the older goes, with its plan.
        let removed = make_room(&mut s, &upload_of(10), limits(40, ROOMY))?;
        assert_eq!(removed.uploads, ids(&[2]));
        assert_eq!(removed.plans, ids(&[3]));
        assert_eq!(removed.blobs, hashes(&[3, 4]));
        assert!(removed.uncharged.is_empty() && removed.lost.is_empty());
        Ok(())
    }

    #[test]
    fn a_deployment_gives_up_its_charge_and_keeps_what_others_hold() -> Result<(), Full> {
        let base = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .deployment(1, ANN, (1, 2), 1);

        let mut s = base.clone().deployment(2, BOB, (1, 2), 2);
        let removed = make_room(&mut s, &upload_of(10), limits(20, ROOMY))?;
        assert_eq!(removed.uncharged, ids(&[1]));
        assert!(removed.lost.is_empty() && removed.blobs.is_empty());

        // Nothing else holds them: it is lost, and no longer listed as one that only gave up its charge.
        let mut s = base;
        let removed = make_room(&mut s, &upload_of(10), limits(20, ROOMY))?;
        assert_eq!(removed.lost, ids(&[1]));
        assert!(removed.uncharged.is_empty());
        assert_eq!(removed.blobs, hashes(&[1, 2]));
        Ok(())
    }

    #[test]
    fn a_rollback_takes_nothing_of_its_deployer_at_their_own_limit() {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .deployment(1, ANN, (1, 2), 1);
        let want = Want {
            principal: ANN,
            charge: 20,
            own_limit: false,
            store: BTreeMap::new(),
            names: hashes(&[1, 2]),
            instead_of: None,
        };
        assert_eq!(
            make_room(&mut s, &want, limits(20, 20)),
            Ok(Removed::default())
        );
    }

    #[test]
    fn the_plan_a_deploy_uses_is_kept_or_the_deploy_is_refused() {
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .upload(1, ANN, 1, 1)
            .plan(2, ANN, (1, 2), 1);
        // The deployment is charged 20, less the plan's 10. The upload and the plan are both named.
        let want = Want {
            principal: ANN,
            charge: 10,
            own_limit: true,
            store: BTreeMap::new(),
            names: hashes(&[1, 2]),
            instead_of: None,
        };
        assert_eq!(
            make_room(&mut s, &want, limits(30, ROOMY)),
            Ok(Removed::default())
        );
        assert_eq!(
            make_room(&mut s, &want, limits(29, ROOMY)),
            Err(Full::Principal)
        );
        assert!(s.plans.contains_key(&id(2)));
    }

    #[test]
    fn the_upload_that_is_replaced_goes_with_its_plans_also_when_there_is_room() -> Result<(), Full>
    {
        let mut s = Storage {
            blobs: BTreeMap::from([(h(1), 10), (h(2), 10), (h(3), 10)]),
            ..Storage::default()
        };
        for (n, hash) in [(1, 1), (2, 2)] {
            s.uploads.insert(
                id(n),
                Upload {
                    principal: ANN,
                    hash: h(hash),
                    at: i64::from(hash),
                    fresh: true,
                },
            );
        }
        s.plans.insert(
            id(3),
            Plan {
                principal: ANN,
                bundle: h(1),
                resolved: h(3),
                at: 1,
                back_to: None,
            },
        );
        let want = Want {
            instead_of: Some(id(1)),
            ..upload_of(5)
        };
        let removed = make_room(&mut s, &want, limits(ROOMY, ROOMY))?;
        assert_eq!(removed.uploads, ids(&[1]));
        assert_eq!(removed.plans, ids(&[3]));
        assert_eq!(removed.blobs, hashes(&[1, 3]));
        assert!(s.uploads.contains_key(&id(2)));
        Ok(())
    }
}
