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

use std::cmp::Reverse;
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
    /// The name of the project it was uploaded to.
    pub project: String,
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
    /// The name of its project.
    pub project: String,
    /// The tar it names. Its maker's upload to the same project holds that one.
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
#[must_use]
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

/// Something that uses stored bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Thing {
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
    counted(storage, want, limits).map(|(removed, _)| removed)
}

/// Removes only the bytes that nothing holds and nothing protects, but for those of `names`.
pub fn sweep(storage: &mut Storage, names: BTreeSet<Hash>) -> Removed {
    let mut room = Room::new(storage.clone(), names, Removed::default());
    room.sweep();
    room.end(storage).0
}

/// [`make_room`], and how many times it looked at something, which a test holds against the number of things.
fn counted(storage: &mut Storage, want: &Want, limits: Limits) -> Result<(Removed, usize), Full> {
    let names = want
        .names
        .iter()
        .chain(want.store.keys())
        .copied()
        .collect();
    let mut own = Own::new(storage.clone(), want.principal, &names);
    if let Some(upload) = want.instead_of {
        own.drop_upload(upload);
    }
    if want.own_limit {
        own.fit(want.charge, limits.principal)?;
    }
    let seen = own.seen;
    let mut room = Room::new(own.storage, names, own.removed);
    room.sweep();
    room.of_workspace(want, limits.workspace)?;
    let (removed, more) = room.end(storage);
    Ok((removed, seen + more))
}

/// The things of one principal, who makes room for their own charge. The stored bytes do not change here.
struct Own {
    storage: Storage,
    removed: Removed,
    /// What the principal is charged now.
    charge: u64,
    /// What may give up its charge, the weakest first.
    open: BTreeSet<(Held, i64, Thing)>,
    /// The live plans by the upload they name. Rollback plans are not here: they hold nothing.
    plans: BTreeMap<(String, Hash), BTreeSet<Uuid>>,
    /// The uploads by project and tar.
    uploads: BTreeMap<(String, Hash), Uuid>,
    seen: usize,
}

impl Own {
    fn new(storage: Storage, principal: Uuid, names: &BTreeSet<Hash>) -> Self {
        let size = |hash: &Hash| storage.blobs.get(hash).copied().unwrap_or(0);
        let (mut charge, mut open) = (0, BTreeSet::new());
        let mut plans: BTreeMap<_, BTreeSet<Uuid>> = BTreeMap::new();
        let mut uploads = BTreeMap::new();
        for (id, p) in &storage.plans {
            if p.principal != principal || p.back_to.is_some() {
                continue;
            }
            charge += size(&p.resolved);
            let upload = (p.project.clone(), p.bundle);
            plans.entry(upload).or_default().insert(*id);
            // A plan that the request deploys is named by its resolved set.
            if !names.contains(&p.resolved) {
                open.insert((Held::Planned, p.at, Thing::Plan(*id)));
            }
        }
        for (id, u) in &storage.uploads {
            if u.principal != principal {
                continue;
            }
            charge += size(&u.hash);
            if names.contains(&u.hash) {
                continue;
            }
            let key = (u.project.clone(), u.hash);
            let held = match u.fresh || plans.contains_key(&key) {
                true => Held::Planned,
                false => Held::Unused,
            };
            open.insert((held, u.at, Thing::Upload(*id)));
            uploads.insert(key, *id);
        }
        for (id, d) in &storage.deployments {
            if d.principal == principal && d.keeps == Keeps::Held {
                charge += size(&d.bundle) + size(&d.resolved);
                if !d.protected {
                    open.insert((Held::Deployed, d.at, Thing::Deployment(*id)));
                }
            }
        }
        Self {
            storage,
            removed: Removed::default(),
            charge,
            open,
            plans,
            uploads,
            seen: 0,
        }
    }

    fn size(&self, hash: &Hash) -> u64 {
        self.storage.blobs.get(hash).copied().unwrap_or(0)
    }

    /// Takes the principal's own things until `more` fits, the least used and then the oldest first.
    fn fit(&mut self, more: u64, limit: u64) -> Result<(), Full> {
        while self.charge.saturating_add(more) > limit {
            let (_, _, thing) = self.open.pop_first().ok_or(Full::Principal)?;
            match thing {
                Thing::Upload(id) => self.drop_upload(id),
                Thing::Plan(id) => self.drop_plan(id),
                Thing::Deployment(id) => self.uncharge(id),
            }
        }
        Ok(())
    }

    /// Removes an upload, with the plans that its uploader made from it. Those of another project stay: they have an
    /// upload of their own.
    fn drop_upload(&mut self, id: Uuid) {
        let Some(upload) = self.storage.uploads.remove(&id) else {
            return;
        };
        self.seen += 1;
        self.charge -= self.size(&upload.hash);
        self.removed.uploads.insert(id);
        for held in [Held::Unused, Held::Planned] {
            self.open.remove(&(held, upload.at, Thing::Upload(id)));
        }
        let key = (upload.project, upload.hash);
        self.uploads.remove(&key);
        for plan in self.plans.remove(&key).unwrap_or_default() {
            self.drop_plan(plan);
        }
    }

    /// Removes a plan. An upload that only this one named is unused from now on.
    fn drop_plan(&mut self, id: Uuid) {
        let Some(plan) = self.storage.plans.remove(&id) else {
            return;
        };
        self.seen += 1;
        self.charge -= self.size(&plan.resolved);
        self.removed.plans.insert(id);
        self.open.remove(&(Held::Planned, plan.at, Thing::Plan(id)));
        let key = (plan.project, plan.bundle);
        let Some(others) = self.plans.get_mut(&key) else {
            return;
        };
        others.remove(&id);
        if !others.is_empty() {
            return;
        }
        self.plans.remove(&key);
        let upload = self.uploads.get(&key);
        if let Some((id, u)) = upload.and_then(|id| Some((*id, self.storage.uploads.get(id)?)))
            && !u.fresh
            && self.open.remove(&(Held::Planned, u.at, Thing::Upload(id)))
        {
            self.open.insert((Held::Unused, u.at, Thing::Upload(id)));
        }
    }

    fn uncharge(&mut self, id: Uuid) {
        self.seen += 1;
        if let Some(d) = self.storage.deployments.get_mut(&id) {
            d.keeps = Keeps::Uncharged;
            let (bundle, resolved) = (d.bundle, d.resolved);
            self.charge -= self.size(&bundle) + self.size(&resolved);
        }
        self.removed.uncharged.insert(id);
    }
}

/// What uses one stored hash.
#[derive(Debug, Default)]
struct Uses {
    /// Everything that needs it and goes with it.
    by: BTreeSet<Thing>,
    /// Those that hold it: the last is the strongest, and the newest of equally strong ones.
    holders: BTreeSet<(Held, i64, Uuid, Thing)>,
}

impl Uses {
    /// How strongly it is held, since when, and who has it on their account.
    fn holder(&self) -> Option<(Held, i64, Uuid)> {
        self.holders
            .last()
            .map(|(held, at, principal, _)| (*held, *at, *principal))
    }
}

/// How strongly a group's hashes are held, and by whom; deployed ones are one group, of nobody.
type Group = (Held, Option<Uuid>);

/// Hashes by the age of their holder, the oldest first.
type Aged = BTreeSet<(i64, Hash)>;

/// The most bytes first.
type Largest = Reverse<(u64, Option<Uuid>)>;

/// The hashes that may be taken, in the order in which they go. Unused and planned ones go from the principal who has
/// the most of them, deployed ones by age alone.
#[derive(Debug, Default)]
struct Queue {
    /// The bytes of each group and its hashes.
    groups: BTreeMap<Group, (u64, Aged)>,
    /// The groups: the weakest first, of these the largest.
    ranks: BTreeSet<(Held, Largest)>,
}

impl Queue {
    /// Adds `hash` of `size` bytes, or takes it out.
    fn set(&mut self, hash: Hash, size: u64, (held, at, who): (Held, i64, Uuid), add: bool) {
        let who = (held != Held::Deployed).then_some(who);
        let (bytes, hashes) = self.groups.entry((held, who)).or_default();
        self.ranks.remove(&(held, Reverse((*bytes, who))));
        if add {
            *bytes += size;
            hashes.insert((at, hash));
        } else {
            *bytes -= size;
            hashes.remove(&(at, hash));
        }
        if hashes.is_empty() {
            self.groups.remove(&(held, who));
        } else {
            self.ranks.insert((held, Reverse((*bytes, who))));
        }
    }

    fn first(&self) -> Option<Hash> {
        let (held, Reverse((_, who))) = self.ranks.first()?;
        let (_, hashes) = self.groups.get(&(*held, *who))?;
        hashes.first().map(|(_, hash)| *hash)
    }
}

/// The workspace's stored bytes by hash, with what uses each. Taking one looks only at what used it, so that all of it
/// together takes about as long as the things are many, not their square: the workspace's lock is held meanwhile.
struct Room {
    storage: Storage,
    removed: Removed,
    /// Hashes that may not be taken: what the request names, and what a protected deployment needs. Neither changes
    /// while room is made.
    protected: BTreeSet<Hash>,
    uses: BTreeMap<Hash, Uses>,
    /// The live plans that go back to a deployment.
    back_to: BTreeMap<Uuid, Vec<Uuid>>,
    queue: Queue,
    /// Hashes that nothing holds and nothing protects.
    loose: BTreeSet<Hash>,
    /// The bytes stored.
    stored: u64,
    seen: usize,
}

impl Room {
    fn new(storage: Storage, names: BTreeSet<Hash>, removed: Removed) -> Self {
        let mut protected = names;
        let mut uses: BTreeMap<Hash, Uses> = BTreeMap::new();
        let mut back_to: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        let mut add = |hash: Hash, thing: Thing, holder: Option<(Held, i64, Uuid)>| {
            let uses = uses.entry(hash).or_default();
            uses.by.insert(thing);
            if let Some((held, at, principal)) = holder {
                uses.holders.insert((held, at, principal, thing));
            }
        };
        for (id, u) in &storage.uploads {
            let held = if u.fresh { Held::Planned } else { Held::Unused };
            let holder = Some((held, u.at, u.principal));
            add(u.hash, Thing::Upload(*id), holder);
        }
        for (id, p) in &storage.plans {
            let holder = match p.back_to {
                None => Some((Held::Planned, p.at, p.principal)),
                Some(deployment) => {
                    back_to.entry(deployment).or_default().push(*id);
                    None
                }
            };
            for hash in [p.bundle, p.resolved] {
                add(hash, Thing::Plan(*id), holder);
            }
        }
        for (id, d) in &storage.deployments {
            let holder = (d.keeps == Keeps::Held).then_some((Held::Deployed, d.at, d.principal));
            for hash in [d.bundle, d.resolved] {
                add(hash, Thing::Deployment(*id), holder);
                if d.protected {
                    protected.insert(hash);
                }
            }
        }
        let (mut queue, mut loose) = (Queue::default(), BTreeSet::new());
        for (hash, size) in storage
            .blobs
            .iter()
            .filter(|(h, _)| !protected.contains(*h))
        {
            match uses.get(hash).and_then(Uses::holder) {
                Some(holder) => queue.set(*hash, *size, holder, true),
                None => {
                    loose.insert(*hash);
                }
            }
        }
        Self {
            stored: storage.blobs.values().sum(),
            storage,
            removed,
            protected,
            uses,
            back_to,
            queue,
            loose,
            seen: 0,
        }
    }

    /// Writes what is left to `storage`, and answers what went and how much was looked at.
    fn end(mut self, storage: &mut Storage) -> (Removed, usize) {
        // One that gave up its charge first and lost its bytes later is only lost.
        self.removed.uncharged = &self.removed.uncharged - &self.removed.lost;
        *storage = self.storage;
        (self.removed, self.seen)
    }

    /// Removes the bytes that nothing holds and nothing protects, until there are none.
    fn sweep(&mut self) {
        while let Some(hash) = self.loose.pop_first() {
            self.take(hash);
        }
    }

    /// Takes hashes until the new bytes fit.
    fn of_workspace(&mut self, want: &Want, limit: u64) -> Result<(), Full> {
        // What the request stores is protected, so this stays as it is.
        let new: u64 = want
            .store
            .iter()
            .filter(|(hash, _)| !self.storage.blobs.contains_key(*hash))
            .map(|(_, size)| size)
            .sum();
        while self.stored + new > limit {
            let hash = self.queue.first().ok_or(Full::Workspace)?;
            self.take(hash);
            self.sweep();
        }
        Ok(())
    }

    /// Takes one hash, and everything that needs it. What these held besides is for [`Self::sweep`].
    fn take(&mut self, hash: Hash) {
        self.seen += 1;
        let uses = self.uses.remove(&hash).unwrap_or_default();
        if let Some(size) = self.storage.blobs.remove(&hash) {
            self.stored -= size;
            if let Some(holder) = uses.holder() {
                self.queue.set(hash, size, holder, false);
            }
        }
        self.removed.blobs.insert(hash);
        for thing in uses.by {
            self.drop(thing);
        }
    }

    /// Removes a thing whose bytes went.
    fn drop(&mut self, thing: Thing) {
        self.seen += 1;
        match thing {
            Thing::Upload(id) => {
                if self.storage.uploads.remove(&id).is_some() {
                    self.removed.uploads.insert(id);
                }
            }
            Thing::Plan(id) => {
                if let Some(p) = self.storage.plans.remove(&id) {
                    self.removed.plans.insert(id);
                    let held = (Held::Planned, p.at, p.principal, thing);
                    self.let_go([p.bundle, p.resolved], held);
                }
            }
            Thing::Deployment(id) => {
                if let Some(d) = self.storage.deployments.remove(&id) {
                    self.removed.lost.insert(id);
                    let held = (Held::Deployed, d.at, d.principal, thing);
                    self.let_go([d.bundle, d.resolved], held);
                    for plan in self.back_to.remove(&id).unwrap_or_default() {
                        self.drop(Thing::Plan(plan));
                    }
                }
            }
        }
    }

    /// Takes a thing out of the uses of `hashes`, which may put each further back in the queue or leave it loose.
    fn let_go(&mut self, hashes: [Hash; 2], held: (Held, i64, Uuid, Thing)) {
        for hash in hashes {
            let Some(uses) = self.uses.get_mut(&hash) else {
                continue;
            };
            let before = uses.holder();
            uses.by.remove(&held.3);
            uses.holders.remove(&held);
            let after = uses.holder();
            if before == after || self.protected.contains(&hash) {
                continue;
            }
            let Some(size) = self.storage.blobs.get(&hash).copied() else {
                continue;
            };
            if let Some(holder) = before {
                self.queue.set(hash, size, holder, false);
            }
            match after {
                Some(holder) => self.queue.set(hash, size, holder, true),
                None => {
                    self.loose.insert(hash);
                }
            }
        }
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
                project: "sales".to_owned(),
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
                project: "sales".to_owned(),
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
                    project: "sales".to_owned(),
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
                project: "sales".to_owned(),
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

    #[test]
    fn the_replaced_upload_leaves_the_plans_of_another_project() -> Result<(), Full> {
        // One tar in two projects, and a plan in the second.
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(3, 10)
            .upload(1, ANN, 1, 1)
            .upload(2, ANN, 1, 2)
            .plan(3, ANN, (1, 3), 3);
        if let Some(u) = s.uploads.get_mut(&id(2)) {
            u.project = "stock".to_owned();
        }
        if let Some(p) = s.plans.get_mut(&id(3)) {
            p.project = "stock".to_owned();
        }
        let want = Want {
            instead_of: Some(id(1)),
            ..upload_of(5)
        };
        let removed = make_room(&mut s, &want, limits(ROOMY, ROOMY))?;
        assert_eq!(removed.uploads, ids(&[1]));
        assert!(removed.plans.is_empty() && removed.blobs.is_empty());
        Ok(())
    }

    #[test]
    fn an_upload_is_unused_again_when_its_last_plan_went() -> Result<(), Full> {
        // The plan is older than its upload. Once it went, the upload is weaker than the other one's plan.
        let mut s = Storage::default()
            .blob(1, 10)
            .blob(2, 10)
            .blob(3, 10)
            .blob(4, 10)
            .plan(1, ANN, (1, 2), 1)
            .plan(2, ANN, (3, 4), 2)
            .upload(3, ANN, 1, 9)
            .upload(4, ANN, 3, 8);
        let removed = make_room(&mut s, &upload_of(20), limits(40, ROOMY))?;
        assert_eq!(removed.plans, ids(&[1]));
        assert_eq!(removed.uploads, ids(&[3]));
        Ok(())
    }

    /// A hash of its own for each number.
    fn wide(n: u64) -> Hash {
        let mut hash = [0; 32];
        hash[..8].copy_from_slice(&n.to_be_bytes());
        hash
    }

    /// Room is made under the workspace's lock: what is looked at may grow with the number of things, not with its
    /// square. The sizes are those the limits of the design note allow.
    #[test]
    fn the_work_grows_with_the_things_and_not_with_their_square() -> Result<(), Full> {
        const DEPLOYMENTS: u64 = 24_000;
        // Every deployment has a resolved set of its own, and every tenth has the tar of the nine before it.
        let mut full = Storage::default();
        for n in 0..DEPLOYMENTS {
            let (bundle, resolved) = (wide(n / 10), wide(DEPLOYMENTS + n));
            full.blobs.insert(bundle, 10);
            full.blobs.insert(resolved, 10);
            let deployment = Deployment {
                principal: id(u128::from(n % 7)),
                bundle,
                resolved,
                at: i64::try_from(n).unwrap_or(i64::MAX),
                keeps: Keeps::Held,
                protected: false,
            };
            full.deployments.insert(id(u128::from(n)), deployment);
        }
        let stored = full.blobs.values().sum::<u64>();
        let things = usize::try_from(DEPLOYMENTS).unwrap_or(usize::MAX);
        let (removed, seen) = counted(&mut full, &upload_of(stored), limits(u64::MAX, stored))?;
        assert_eq!(removed.lost.len(), things);
        assert!(seen <= 4 * things, "{seen}");

        // All uploads of one principal with a plan each, and all of them go at their own limit.
        const UPLOADS: u64 = 20_000;
        let mut own = Storage::default();
        for n in 0..UPLOADS {
            let (bundle, resolved) = (wide(n), wide(UPLOADS + n));
            own.blobs.insert(bundle, 10);
            own.blobs.insert(resolved, 10);
            let at = i64::try_from(n).unwrap_or(i64::MAX);
            let upload = Upload {
                principal: ANN,
                project: "sales".to_owned(),
                hash: bundle,
                at,
                fresh: false,
            };
            own.uploads.insert(id(u128::from(n)), upload);
            let plan = Plan {
                principal: ANN,
                project: "sales".to_owned(),
                bundle,
                resolved,
                at,
                back_to: None,
            };
            own.plans.insert(id(u128::from(n)), plan);
        }
        let things = usize::try_from(UPLOADS).unwrap_or(usize::MAX);
        let (removed, seen) = counted(&mut own, &upload_of(10), limits(10, u64::MAX))?;
        assert_eq!(
            (removed.uploads.len(), removed.plans.len()),
            (things, things)
        );
        assert!(seen <= 6 * things, "{seen}");
        Ok(())
    }
}
