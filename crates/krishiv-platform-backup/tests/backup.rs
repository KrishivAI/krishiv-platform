// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A backup through a store in memory: written, read, and refused in each way it can be wrong.
#![expect(
    clippy::unwrap_used,
    reason = "a test fixture that does not parse fails the test at once"
)]

use std::collections::BTreeMap;
use std::io::Read as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};

use aws_lc_rs::signature::Ed25519KeyPair;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use jiff::{SignedDuration, Timestamp};
use krishiv_platform_backup::{
    BackupError, Facts, KeepRecord, Kept, Kit, MANIFEST_FORMAT, Manifest, PART_BYTES, Part, Place,
    Sealer, Vault, Why, WorkerKeys, YOUNG, abandoned, expired, fetch_manifest, new_keys, open,
    own_manifest, put_manifest, read_back, remove,
};
use krishiv_platform_ext::storage::{ObjectEntry, Prefix, StorageError};
use sha2::{Digest as _, Sha256};
use tokio::runtime::Runtime;
use uuid::Uuid;

/// What the store does with a new object.
const STORES: u8 = 0;
/// It stores the object and its answer is lost.
const STORES_SILENTLY: u8 = 1;
/// Its answer is lost and nothing is stored.
const LOSES: u8 = 2;

#[derive(Default)]
struct Memory {
    files: Mutex<BTreeMap<String, Vec<u8>>>,
    deleted: Mutex<Vec<String>>,
    puts: AtomicU8,
}

impl Memory {
    fn names(&self) -> Vec<String> {
        let files = self.files.lock().unwrap();
        files
            .keys()
            .map(|k| k.rsplit('/').next().unwrap().to_owned())
            .collect()
    }

    fn change(&self, name: &str, change: impl FnOnce(&mut Vec<u8>)) {
        let mut files = self.files.lock().unwrap();
        let (_, bytes) = files.iter_mut().find(|(k, _)| k.ends_with(name)).unwrap();
        change(bytes);
    }

    fn drop_file(&self, name: &str) {
        self.files.lock().unwrap().retain(|k, _| !k.ends_with(name));
    }
}

impl Vault for Memory {
    async fn put_new(&self, key: &Prefix, body: Vec<u8>) -> Result<(), StorageError> {
        let key = key.as_str().to_owned();
        let mode = self.puts.load(Ordering::Relaxed);
        let mut files = self.files.lock().unwrap();
        if files.contains_key(&key) {
            return Err(StorageError::AlreadyExists { key });
        }
        if mode != LOSES {
            files.insert(key.clone(), body);
        }
        if mode == STORES {
            return Ok(());
        }
        Err(StorageError::WriteUnknown {
            source: Box::new(StorageError::WriteTimeout { key: key.clone() }),
            key,
        })
    }

    async fn sha256(&self, key: &Prefix, max: u64) -> Result<[u8; 32], StorageError> {
        Ok(Sha256::digest(self.read(key, max).await?).into())
    }

    async fn read(&self, key: &Prefix, max: u64) -> Result<Vec<u8>, StorageError> {
        let key = key.as_str().to_owned();
        let files = self.files.lock().unwrap();
        match files.get(&key) {
            None => Err(StorageError::NotFound { key }),
            Some(bytes) if bytes.len() as u64 > max => {
                Err(StorageError::TooLargeToRead { key, max })
            }
            Some(bytes) => Ok(bytes.clone()),
        }
    }

    async fn list(&self, folder: &Prefix) -> Result<Vec<ObjectEntry>, StorageError> {
        let files = self.files.lock().unwrap();
        Ok(files
            .iter()
            .filter(|(key, _)| key.starts_with(folder.as_str()))
            .map(|(key, bytes)| ObjectEntry {
                key: key.clone(),
                size: bytes.len() as u64,
            })
            .collect())
    }

    async fn delete(&self, key: &Prefix) -> Result<(), StorageError> {
        self.files.lock().unwrap().remove(key.as_str());
        self.deleted.lock().unwrap().push(key.as_str().to_owned());
        Ok(())
    }
}

/// An installation: its keys, its kit, a store and a dump of a few small parts.
struct Fixture {
    folder: tempfile::TempDir,
    runtime: Runtime,
    vault: Memory,
    keys: WorkerKeys,
    kit: Kit,
    place: Place,
    facts: Facts,
    dump: Vec<u8>,
    part_bytes: usize,
}

/// Larger than `age`'s header, as a real part is: `age` turns the store's error into text while it writes that.
const PART: usize = 3000;

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn fixture() -> Fixture {
    let folder = tempfile::tempdir().unwrap();
    let installation_id = Uuid::now_v7();
    let (keys, kit) = keys_in(&folder, "worker.json", installation_id);
    Fixture {
        folder,
        runtime: tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap(),
        vault: Memory::default(),
        keys,
        kit,
        place: Place {
            installation_id,
            backup_id: Uuid::now_v7(),
        },
        facts: Facts {
            rows: BTreeMap::from([("public.a".to_owned(), 3), ("public.b".to_owned(), 0)]),
            settings_file: Some("[backup]\n".to_owned()),
        },
        dump: (0..10_000_u32).flat_map(u32::to_be_bytes).collect(),
        part_bytes: PART,
    }
}

fn keys_in(folder: &tempfile::TempDir, name: &str, installation_id: Uuid) -> (WorkerKeys, Kit) {
    let file = folder.path().join(name);
    let (worker, kit) = new_keys(
        installation_id,
        at("2026-12-22T20:00:00Z"),
        [("root.key".to_owned(), b"root".to_vec())],
        "aa11".to_owned(),
    )
    .unwrap();
    std::fs::write(&file, &*worker).unwrap();
    (WorkerKeys::read(&file).unwrap(), kit)
}

impl Fixture {
    fn seal(&self) -> Result<Vec<Part>, BackupError> {
        let mut sealer = Sealer::new(
            &self.vault,
            self.place,
            self.runtime.handle().clone(),
            &self.keys,
            &self.facts,
            self.part_bytes,
        )?;
        assert_eq!(
            sealer.copy(&mut self.dump.as_slice())?,
            self.dump.len() as u64
        );
        sealer.finish()
    }

    fn manifest(&self, parts: Vec<Part>) -> Manifest {
        Manifest {
            format: MANIFEST_FORMAT,
            installation_id: self.place.installation_id,
            backup_id: self.place.backup_id,
            why: Why::Regular,
            platform_version: "0.3.0".to_owned(),
            schema_release: "0.3".to_owned(),
            newest_migration: 20_261_222_210_000,
            postgres_version: "16.4".to_owned(),
            started_at: at("2026-12-22T21:00:00Z"),
            finished_at: at("2026-12-22T21:01:00Z"),
            keys: self.keys.fingerprint(),
            authority_fingerprint: "aa11".to_owned(),
            parts,
        }
    }

    /// A whole backup.
    fn back_up(&self) -> Manifest {
        let manifest = self.manifest(self.seal().unwrap());
        self.runtime
            .block_on(put_manifest(&self.vault, &self.keys, &manifest))
            .unwrap();
        manifest
    }

    fn fetch(&self, kit: &Kit, place: Place) -> Result<Manifest, BackupError> {
        self.runtime
            .block_on(fetch_manifest(&self.vault, kit, place))
    }

    fn restore(&self, manifest: &Manifest) -> Result<(Facts, Vec<u8>), BackupError> {
        let runtime = self.runtime.handle().clone();
        let mut opened = open(&self.vault, runtime, &self.kit, manifest)?;
        let mut dump = Vec::new();
        opened
            .read_to_end(&mut dump)
            .map_err(|e| BackupError::from_stream("reading", e))?;
        Ok((opened.facts, dump))
    }

    /// Replaces the manifest's file by `payload`, signed with the worker's key as the format says.
    fn sign_by_hand(&self, payload: &str) {
        let file = std::fs::read(self.folder.path().join("worker.json")).unwrap();
        let file: serde_json::Value = serde_json::from_slice(&file).unwrap();
        let pkcs8 = STANDARD
            .decode(file["signing_key"].as_str().unwrap())
            .unwrap();
        let message = format!("krishiv-platform-backup-manifest-v1\n{payload}");
        let signature = Ed25519KeyPair::from_pkcs8(&pkcs8)
            .unwrap()
            .sign(message.as_bytes());
        let signed = serde_json::json!({
            "payload": payload,
            "signature": STANDARD.encode(signature.as_ref()),
        });
        self.vault.change("manifest.json", |bytes| {
            *bytes = signed.to_string().into_bytes();
        });
    }
}

#[test]
fn a_backup_is_read_back_as_it_was_written() {
    let f = fixture();
    let written = f.back_up();
    let parts = &written.parts;
    assert!(parts.len() > 10, "{}", parts.len());
    let (last, full) = parts.split_last().unwrap();
    assert!(full.iter().all(|p| p.size == PART as u64));
    assert!((1..=PART as u64).contains(&last.size));
    f.runtime
        .block_on(read_back(&f.vault, f.place, parts))
        .unwrap();

    let names = f.vault.names();
    assert_eq!(names.len(), parts.len() + 1);
    assert_eq!(names.first().unwrap(), "manifest.json");
    assert_eq!(names.get(1).unwrap(), "part-00001");
    let stored: usize = {
        let files = f.vault.files.lock().unwrap();
        let of_parts = files.iter().filter(|(k, _)| k.contains("/part-"));
        of_parts.map(|(_, bytes)| bytes.len()).sum()
    };
    assert_eq!(written.size_bytes(), Some(stored as u64));

    let read = f.fetch(&f.kit, f.place).unwrap();
    assert_eq!(read, written);
    let (facts, dump) = f.restore(&read).unwrap();
    assert_eq!(facts, f.facts);
    assert!(dump == f.dump, "the dump differs");
}

/// `age` hands over its header and each chunk whole, so one write fills many parts.
#[test]
fn one_write_fills_as_many_parts_as_it_needs() {
    let mut f = fixture();
    f.part_bytes = 7;
    f.dump.truncate(500);
    let written = f.back_up();
    let (last, full) = written.parts.split_last().unwrap();
    assert!(full.len() > 100, "{}", full.len());
    assert!(full.iter().all(|p| p.size == 7));
    assert!((1..=7).contains(&last.size));
    let (facts, dump) = f.restore(&written).unwrap();
    assert_eq!(facts, f.facts);
    assert!(dump == f.dump, "the dump differs");
}

#[test]
fn an_empty_dump_and_no_tables_are_a_backup() {
    let mut f = fixture();
    f.dump.clear();
    f.facts = Facts::default();
    f.back_up();
    let read = f.fetch(&f.kit, f.place).unwrap();
    assert_eq!(f.restore(&read).unwrap(), (Facts::default(), Vec::new()));
}

#[test]
fn a_changed_or_missing_part_is_refused_by_its_number() {
    for number in [1_usize, 2, 9] {
        for (what, change) in [
            ("a bit", (|b: &mut Vec<u8>| b[7] ^= 1) as fn(&mut Vec<u8>)),
            ("longer", |b| b.push(0)),
            ("shorter", |b| b.truncate(3)),
            ("gone", Vec::clear),
        ] {
            let f = fixture();
            let manifest = f.back_up();
            let name = format!("part-{number:05}");
            if what == "gone" {
                f.vault.drop_file(&name);
            } else {
                f.vault.change(&name, change);
            }
            let read = f
                .runtime
                .block_on(read_back(&f.vault, f.place, &manifest.parts));
            let restored = f.restore(&manifest);
            for got in [read.err(), restored.err()] {
                assert!(
                    matches!(got, Some(BackupError::BadPart { number: n }) if n == number),
                    "{what} {number}: {got:?}"
                );
            }
        }
    }
}

#[test]
fn a_part_larger_than_any_that_is_written_is_refused_before_it_is_read() {
    let f = fixture();
    let mut manifest = f.back_up();
    manifest.parts[1].size = PART_BYTES as u64 + 1;
    let got = f.restore(&manifest).err();
    assert!(
        matches!(got, Some(BackupError::BadPart { number: 2 })),
        "{got:?}"
    );
}

#[test]
fn a_changed_manifest_is_refused() {
    let f = fixture();
    f.back_up();
    let whole = f.vault.files.lock().unwrap().clone();
    let changes: [fn(&mut Vec<u8>); 4] = [
        |b| {
            *b = String::from_utf8(b.clone())
                .unwrap()
                .replace("0.3.0", "0.3.1")
                .into_bytes()
        },
        |b| b.truncate(b.len() / 2),
        Vec::clear,
        |b| *b = br#"{"payload":"{}","signature":"AAAA"}"#.to_vec(),
    ];
    for change in changes {
        f.vault.files.lock().unwrap().clone_from(&whole);
        let before = whole.clone();
        f.vault.change("manifest.json", change);
        assert_ne!(*f.vault.files.lock().unwrap(), before);
        let got = f.fetch(&f.kit, f.place);
        assert!(matches!(got, Err(BackupError::BadSignature)), "{got:?}");
    }
}

#[test]
fn a_kit_reads_only_its_installations_backups_of_its_keys() {
    let f = fixture();
    f.back_up();

    let (_, stranger) = keys_in(&f.folder, "stranger.json", Uuid::now_v7());
    let got = f.fetch(&stranger, f.place);
    assert!(
        matches!(got, Err(BackupError::OtherInstallation { .. })),
        "{got:?}"
    );

    // The same installation after `init --replace`: the message names the kit that is needed.
    let (_, newer) = keys_in(&f.folder, "newer.json", f.place.installation_id);
    let got = f.fetch(&newer, f.place);
    assert!(
        matches!(&got, Err(BackupError::OtherKeys { kit, backup })
            if kit == newer.fingerprint().as_str() && backup == f.kit.fingerprint().as_str()),
        "{got:?}"
    );
}

/// What the worker counts a backup by: only one its own keys signed.
#[test]
fn the_worker_knows_its_own_backups_from_any_other() {
    let f = fixture();
    let own = |keys: &WorkerKeys| f.runtime.block_on(own_manifest(&f.vault, keys, f.place));
    let got = own(&f.keys);
    assert!(
        matches!(got, Err(BackupError::NoManifest { backup }) if backup == f.place.backup_id),
        "{got:?}"
    );

    let written = f.back_up();
    assert_eq!(own(&f.keys).unwrap(), written);

    let (newer, _) = keys_in(&f.folder, "newer.json", f.place.installation_id);
    let got = own(&newer);
    assert!(
        matches!(&got, Err(BackupError::OtherKeys { kit, .. })
            if kit == newer.fingerprint().as_str()),
        "{got:?}"
    );

    // An upgrade's backup cannot be passed off as a regular one, nor the other way round.
    f.vault.change("manifest.json", |bytes| {
        let text = String::from_utf8(bytes.clone()).unwrap();
        let changed = text.replace("regular", "upgrade");
        assert_ne!(changed, text);
        *bytes = changed.into_bytes();
    });
    let got = own(&f.keys);
    assert!(matches!(got, Err(BackupError::BadSignature)), "{got:?}");
}

#[test]
fn a_signed_manifest_in_another_folder_is_refused() {
    let f = fixture();
    f.back_up();
    let other = Place {
        backup_id: Uuid::now_v7(),
        ..f.place
    };
    let got = f.fetch(&f.kit, other);
    assert!(
        matches!(got, Err(BackupError::NoManifest { backup }) if backup == other.backup_id),
        "{got:?}"
    );
    let mut files = f.vault.files.lock().unwrap();
    let copies: Vec<_> = files
        .iter()
        .map(|(key, bytes)| {
            let key = key.replace(&f.place.backup_id.to_string(), &other.backup_id.to_string());
            (key, bytes.clone())
        })
        .collect();
    files.extend(copies);
    drop(files);
    let got = f.fetch(&f.kit, other);
    assert!(
        matches!(got, Err(BackupError::BadManifest { .. })),
        "{got:?}"
    );
}

#[test]
fn a_signed_manifest_of_a_newer_format_or_without_parts_says_so() {
    let f = fixture();
    let manifest = f.back_up();
    // Signed as the format is written down, so this also holds the format still.
    f.sign_by_hand(&serde_json::to_string(&manifest).unwrap());
    assert_eq!(f.fetch(&f.kit, f.place).unwrap(), manifest);

    f.sign_by_hand(r#"{"format":2,"something":"new"}"#);
    let got = f.fetch(&f.kit, f.place);
    assert!(
        matches!(got, Err(BackupError::NewerFormat { found: 2, known: 1 })),
        "{got:?}"
    );

    f.sign_by_hand(&serde_json::to_string(&f.manifest(Vec::new())).unwrap());
    let got = f.fetch(&f.kit, f.place);
    assert!(
        matches!(got, Err(BackupError::BadManifest { .. })),
        "{got:?}"
    );
}

#[test]
fn a_write_without_an_answer_counts_only_when_the_store_has_the_bytes() {
    let f = fixture();
    f.vault.puts.store(STORES_SILENTLY, Ordering::Relaxed);
    f.back_up();
    let read = f.fetch(&f.kit, f.place).unwrap();
    assert!(f.restore(&read).unwrap().1 == f.dump);

    let f = fixture();
    f.vault.puts.store(LOSES, Ordering::Relaxed);
    let got = f.seal();
    assert!(
        matches!(
            got,
            Err(BackupError::Store(StorageError::WriteUnknown { .. }))
        ),
        "{got:?}"
    );
}

#[test]
fn a_backup_that_was_cut_short_is_none_and_the_next_one_is_good() {
    let mut f = fixture();
    let mut sealer = Sealer::new(
        &f.vault,
        f.place,
        f.runtime.handle().clone(),
        &f.keys,
        &f.facts,
        PART,
    )
    .unwrap();
    // More than one of `age`'s chunks, so parts are stored before the end.
    sealer.copy(&mut vec![0_u8; 200_000].as_slice()).unwrap();
    drop(sealer);
    assert!(!f.vault.names().is_empty());
    let got = f.fetch(&f.kit, f.place);
    assert!(
        matches!(got, Err(BackupError::NoManifest { .. })),
        "{got:?}"
    );

    // Its folder is never written again.
    let got = f.seal();
    assert!(
        matches!(
            got,
            Err(BackupError::Store(StorageError::AlreadyExists { .. }))
        ),
        "{got:?}"
    );
    f.place.backup_id = Uuid::now_v7();
    f.back_up();
    let read = f.fetch(&f.kit, f.place).unwrap();
    assert!(f.restore(&read).unwrap().1 == f.dump);
}

#[test]
fn a_backup_is_removed_manifest_first_and_alone() {
    let mut f = fixture();
    f.back_up();
    let first = f.place;
    f.place.backup_id = Uuid::now_v7();
    f.back_up();
    f.runtime.block_on(remove(&f.vault, first)).unwrap();
    let deleted = f.vault.deleted.lock().unwrap().clone();
    assert!(deleted.first().unwrap().ends_with("/manifest.json"));
    assert!(
        deleted
            .iter()
            .all(|k| k.contains(&first.backup_id.to_string()))
    );
    assert!(f.fetch(&f.kit, first).is_err());
    let read = f.fetch(&f.kit, f.place).unwrap();
    assert!(f.restore(&read).unwrap().1 == f.dump);
}

#[test]
fn the_two_key_files_hold_different_private_keys() {
    let f = fixture();
    let worker = std::fs::read_to_string(f.folder.path().join("worker.json")).unwrap();
    let kit = String::from_utf8(f.kit.to_text().unwrap().to_vec()).unwrap();

    // The worker's file has no private key that decrypts; the kit has no private key that signs. The worker's is one
    // line: `krishiv-host` tells the two apart by it.
    assert!(!worker.contains('\n'));
    assert!(!worker.to_uppercase().contains("SECRET-KEY"));
    assert!(kit.to_uppercase().contains("SECRET-KEY"));
    let signing: serde_json::Value = serde_json::from_str(&worker).unwrap();
    assert!(!kit.contains(signing["signing_key"].as_str().unwrap()));

    // The kit read from its text opens the backup and still has the authority.
    f.back_up();
    let read = Kit::parse(kit.as_bytes()).unwrap();
    assert_eq!(read.fingerprint(), &f.keys.fingerprint());
    assert_eq!(read.authority_fingerprint(), "aa11");
    assert_eq!(
        read.authority().collect::<Vec<_>>(),
        [("root.key", b"root".as_slice())]
    );
    f.fetch(&read, f.place).unwrap();

    // A new kit for a changed authority opens the same backups.
    let renewed = read
        .with_authority(
            Timestamp::UNIX_EPOCH,
            [("root.key".to_owned(), b"next".to_vec())],
            "bb22".to_owned(),
        )
        .unwrap();
    assert_eq!(renewed.authority_fingerprint(), "bb22");
    assert_eq!(renewed.made_at(), Timestamp::UNIX_EPOCH);
    assert_eq!(
        renewed.authority().collect::<Vec<_>>(),
        [("root.key", b"next".as_slice())]
    );
    f.fetch(&renewed, f.place).unwrap();
}

#[test]
fn a_kit_that_cannot_be_used_is_refused_without_quoting_it() {
    let f = fixture();
    let good: serde_json::Value = serde_json::from_slice(&f.kit.to_text().unwrap()).unwrap();
    let with = |field: &str, value: serde_json::Value| {
        let mut kit = good.clone();
        kit[field] = value;
        kit.to_string()
    };
    for (n, text) in [
        "hush".to_owned(),
        with("format", 2.into()),
        with("root_key", "hush".into()),
        with("identity", "hush".into()),
        with("verifying_key", "hush".into()),
        with("authority", serde_json::json!({"root.key": "hush!"})),
        with("authority", serde_json::json!({"../root.key": "aHVzaA=="})),
        with("authority", serde_json::json!({"/etc/hush": "aHVzaA=="})),
    ]
    .into_iter()
    .enumerate()
    {
        let path = f.folder.path().join(format!("bad-{n}.json"));
        std::fs::write(&path, text).unwrap();
        let error = Kit::read(&path).unwrap_err();
        assert!(
            matches!(error, BackupError::KeyFile { .. }),
            "{n}: {error:?}"
        );
        assert!(
            !format!("{error} {error:?}").contains("hush"),
            "{n}: {error:?}"
        );
    }
    let shown = format!("{:?} {:?}", f.kit, f.keys);
    assert!(!shown.to_uppercase().contains("SECRET-KEY"), "{shown}");
}

fn kept(id: u128, why: Why, hour: i64) -> Kept {
    Kept {
        id: Uuid::from_u128(id),
        why,
        finished_at: Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hour),
    }
}

#[test]
fn the_oldest_regular_backups_and_all_but_the_last_upgrades_expire() {
    let all = [
        kept(1, Why::Regular, 1),
        kept(4, Why::Regular, 4),
        kept(2, Why::Regular, 2),
        kept(3, Why::Regular, 3),
        kept(11, Why::Upgrade, 0),
        kept(12, Why::Upgrade, 5),
    ];
    let ids = |keep| {
        let mut ids: Vec<u128> = expired(&all, keep, SignedDuration::ZERO, hour(5))
            .iter()
            .map(Uuid::as_u128)
            .collect();
        ids.sort_unstable();
        ids
    };
    assert_eq!(ids(2), [1, 2, 11]);
    assert_eq!(ids(4), [11]);
    assert_eq!(ids(90), [11]);
    // Never the last one.
    assert_eq!(ids(0), [1, 2, 3, 11]);
    assert!(expired(&[], 7, SignedDuration::ZERO, hour(5)).is_empty());
}

#[test]
fn no_regular_backup_younger_than_seven_days_expires() {
    // One good backup, then a hundred within hours, and one of a clock that was wrong.
    let mut all = vec![kept(1, Why::Regular, 0)];
    all.extend((2..102).map(|id| kept(id, Why::Regular, 1)));
    all.push(kept(200, Why::Regular, 9_999));
    let at = |hours| expired(&all, 7, YOUNG, hour(hours));
    assert!(at(7 * 24 - 1).is_empty());
    assert_eq!(at(7 * 24), [Uuid::from_u128(1)]);
    // The newest seven stay at any age: the wrong clock's and six others.
    assert_eq!(at(7 * 24 + 1).len(), 102 - 7);
}

fn hour(hours: i64) -> Timestamp {
    Timestamp::UNIX_EPOCH + SignedDuration::from_hours(hours)
}

/// The number in force after the schedule was seen to say each `keep` at its hour.
fn in_force(seen: &[(u32, i64)]) -> Option<u32> {
    seen.iter()
        .fold(KeepRecord::default(), |record, (keep, at)| {
            record.seen(*keep, hour(*at))
        })
        .in_force()
}

#[test]
fn a_lower_number_of_backups_waits_seven_days_and_a_higher_one_does_not() {
    const WEEK: i64 = 7 * 24;
    // A new record deletes nothing at first.
    assert_eq!(KeepRecord::default().in_force(), None);
    assert_eq!(in_force(&[(7, 0), (7, WEEK - 1)]), None);
    assert_eq!(in_force(&[(7, 0), (7, WEEK)]), Some(7));

    let after = |more: &[(u32, i64)]| {
        let mut seen = vec![(7, -WEEK), (7, 0)];
        seen.extend(more);
        in_force(&seen)
    };
    assert_eq!(after(&[]), Some(7));
    assert_eq!(after(&[(9, 1)]), Some(9));
    assert_eq!(after(&[(1, 1)]), Some(7));
    assert_eq!(after(&[(1, 1), (1, WEEK)]), Some(7));
    assert_eq!(after(&[(1, 1), (1, WEEK + 1)]), Some(1));
    // Raised in time: the wait is over, and a later lowering starts its own.
    assert_eq!(after(&[(1, 1), (7, 2), (1, 3), (1, WEEK + 2)]), Some(7));
    // Lower still: the seven days start again.
    assert_eq!(after(&[(3, 1), (1, 100), (1, WEEK + 1)]), Some(7));
    assert_eq!(after(&[(3, 1), (1, 100), (1, WEEK + 100)]), Some(1));
    // Less low: it has waited as long.
    assert_eq!(after(&[(1, 1), (3, 100), (3, WEEK + 1)]), Some(3));
}

#[test]
fn a_clock_that_was_ahead_does_not_stop_a_lower_number_for_good() {
    const WEEK: i64 = 7 * 24;
    assert_eq!(
        in_force(&[(7, 100_000), (7, 0), (7, WEEK - 1)]),
        None,
        "the seven days count from the right time"
    );
    assert_eq!(in_force(&[(7, 100_000), (7, 0), (7, WEEK)]), Some(7));
}

/// The backup in `tests/fixtures/backup-v1`, made once by `make_the_fixture`.
const OLD: Place = Place {
    installation_id: Uuid::from_u128(0x019b_4b1e_0000_7000_8000_0000_0000_0001),
    backup_id: Uuid::from_u128(0x019b_4b1e_0000_7000_8000_0000_0000_0002),
};
const OLD_DUMP: &[u8] = b"the dump of the first format";

fn old_folder() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/backup-v1")
}

/// Every later version must open the backups of the first format. When this fails, the reading code is wrong, or
/// `age` changed its format: do not make the files again.
#[test]
fn a_backup_of_the_first_format_still_opens() {
    let folder = old_folder();
    let mut f = fixture();
    f.kit = Kit::read(&folder.join("kit")).unwrap();
    f.place = OLD;
    for name in ["manifest.json", "part-00001"] {
        let key = format!(
            "{}/{name}",
            OLD.folder().unwrap().as_str().trim_end_matches('/')
        );
        let bytes = std::fs::read(folder.join(name)).unwrap();
        f.vault.files.lock().unwrap().insert(key, bytes);
    }
    let manifest = f.fetch(&f.kit, OLD).unwrap();
    assert_eq!(manifest.why, Why::Regular);
    assert_eq!(manifest.finished_at, at("2026-12-22T21:01:00Z"));
    let (facts, dump) = f.restore(&manifest).unwrap();
    assert_eq!(facts, f.facts);
    assert_eq!(dump, OLD_DUMP);
    let authority: Vec<_> = f.kit.authority().collect();
    assert_eq!(authority, [("root.key", b"root".as_slice())]);
}

/// Writes the files of the test above. Its keys are made here, protect nothing, and open only that backup.
#[test]
#[ignore = "run once for a new format, into a new folder"]
fn make_the_fixture() {
    let folder = old_folder();
    std::fs::create_dir_all(&folder).unwrap();
    let mut f = fixture();
    let (keys, kit) = keys_in(&f.folder, "old.json", OLD.installation_id);
    f.keys = keys;
    f.kit = kit;
    f.place = OLD;
    f.dump = OLD_DUMP.to_vec();
    f.part_bytes = 1 << 20;
    f.back_up();
    std::fs::write(folder.join("kit"), &*f.kit.to_text().unwrap()).unwrap();
    for (key, bytes) in f.vault.files.lock().unwrap().iter() {
        std::fs::write(folder.join(key.rsplit('/').next().unwrap()), bytes).unwrap();
    }
}

#[test]
fn only_old_backups_of_this_installation_without_a_manifest_are_abandoned() {
    let now = at("2026-12-22T21:00:00Z");
    let made = |hours: i64| {
        let at = now - SignedDuration::from_hours(hours);
        let seconds = u64::try_from(at.as_second()).unwrap();
        Uuid::new_v7(uuid::Timestamp::from_unix(uuid::NoContext, seconds, 0))
    };
    let (ours, other) = (Uuid::now_v7(), Uuid::now_v7());
    let (old, running, whole, young, foreign) = (made(25), made(26), made(27), made(23), made(28));
    let shared = made(30);
    let file = |installation: Uuid, backup: &str, name: &str| ObjectEntry {
        key: format!("_krishiv_backups/{installation}/{backup}/{name}"),
        size: 1,
    };
    let files = [
        file(ours, &old.to_string(), "part-00001"),
        file(ours, &old.to_string(), "part-00002"),
        file(ours, &running.to_string(), "part-00001"),
        file(ours, &whole.to_string(), "part-00001"),
        file(ours, &whole.to_string(), "manifest.json"),
        file(ours, &young.to_string(), "part-00001"),
        file(other, &foreign.to_string(), "part-00001"),
        // Someone else's file is in the folder.
        file(ours, &shared.to_string(), "part-00001"),
        file(ours, &shared.to_string(), "part-1.txt"),
        // Not written here: another spelling, no version 7 id, no id at all.
        file(ours, &made(29).to_string().to_uppercase(), "part-00001"),
        file(ours, &Uuid::from_u128(5).to_string(), "part-00001"),
        file(ours, "notes", "part-00001"),
    ];
    assert_eq!(abandoned(&files, ours, Some(running), now), [old]);
}
