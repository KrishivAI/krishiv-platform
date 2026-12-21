// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Renewal of the two issuing certificates from the root (HQ1-2c).
//!
//! The program issuing and server-certificate CAs live [`ISSUER_LIFE`]. With less than [`ISSUER_RENEW_LEFT`] left on
//! either (or once one has ended, while the root has not), [`Authority::renew`] signs both again with the root:
//! **the same key and the same subject**, a new serial and a new validity (cut to the root's `notAfter`). A member's
//! engine anchored at the old program issuing certificate (its `krishiv.auth.clientCa`) keeps taking `platformd`'s
//! leaves, old and new, because a trust anchor is its subject and key, not its validity; `platformd`, anchored at the
//! root, takes a member's server leaf from either certificate. The root and so the install's kept fingerprint do not
//! change, and the file keeps its form ([`KEYS_VERSION`](super::KEYS_VERSION) is not stepped). Writing the new
//! certificate to the running members is the compute pass's, which compares each member's trust with the current one.
//!
//! The file is replaced by a rename over it, under the directory's lock file ([`LOCK_FILE`]), so two renewals at once
//! (two replicas on one volume) make one: the second finds nothing due. An authority that is not due is read without
//! the lock, so a directory that cannot be written is a failure only once there is something to write.
//!
//! An issuing certificate that is **not valid yet** (it was signed while the clock was ahead) is due too: it is signed
//! again from the corrected clock. The caller keeps a wrong clock from signing in the first place
//! ([`Authority::renewal_pending`]).

use std::fs::{self, OpenOptions, TryLockError};
use std::io;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime};

use x509_cert::Certificate;
use x509_cert::der::asn1::ObjectIdentifier;
use x509_cert::der::oid::db::rfc5280::{ID_KP_CLIENT_AUTH, ID_KP_SERVER_AUTH};

use super::{
    Authority, AuthorityError, ISSUER_LIFE, Issuer, KEYS_FILE, Kind, Profile, TEMP_PREFIX,
    not_after, remove_stale_temps, sha256, sign, spki, sync_dir_and_parent, unexpired,
};

/// The record of a renewal, in `install_audit_records`.
pub const RENEW_ACTION: &str = "install_authority.renew";
/// An issuing certificate with less than this left is renewed (and, until it is, logged as expiring).
pub const ISSUER_RENEW_LEFT: Duration = Duration::from_secs(30 * 24 * 3600);
/// The lock file of the authority directory, held by a renewal for its read and rename.
pub const LOCK_FILE: &str = ".keys.lock";
/// How long a renewal waits for [`LOCK_FILE`] before it gives up until its next run.
pub const LOCK_WAIT: Duration = Duration::from_secs(30);
/// The pause between two tries at the lock.
const LOCK_PAUSE: Duration = Duration::from_millis(50);

/// Holds the directory's lock until dropped.
#[derive(Debug)]
pub(crate) struct DirLock(fs::File);

impl DirLock {
    /// Takes the lock of `dir` (made `0600` when it is not there), waiting at most `wait` for a holder.
    pub(crate) fn take(dir: &Path, wait: Duration) -> Result<Self, AuthorityError> {
        let path = dir.join(LOCK_FILE);
        let failed = |source| AuthorityError::Io {
            path: path.clone(),
            source,
        };
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(failed)?;
        let started = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self(file)),
                Err(TryLockError::Error(source)) => return Err(failed(source)),
                Err(TryLockError::WouldBlock) if started.elapsed() >= wait => {
                    return Err(failed(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "another process holds the authority's lock",
                    )));
                }
                Err(TryLockError::WouldBlock) => std::thread::sleep(LOCK_PAUSE),
            }
        }
    }
}

impl Drop for DirLock {
    fn drop(&mut self) {
        let _unlocked = self.0.unlock();
    }
}

impl Authority {
    /// The earliest `notAfter` of the two issuing certificates (not the root's).
    #[must_use]
    pub fn issuing_not_after(&self) -> SystemTime {
        not_after(&self.program.cert).min(not_after(&self.server.cert))
    }

    /// The SHA-256 of the program issuing certificate's DER, lower-case hex: a renewal changes it (the root's stays),
    /// so it names the renewal in the install's records.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the certificate does not encode.
    pub fn program_ca_sha256(&self) -> Result<String, AuthorityError> {
        sha256(&self.program.cert)
    }

    /// The SHA-256 of the server-certificate CA's DER, lower-case hex: the member leaves issued before a renewal
    /// carry the old one in their chain.
    ///
    /// # Errors
    /// [`AuthorityError::Build`] when the certificate does not encode.
    pub fn server_ca_sha256(&self) -> Result<String, AuthorityError> {
        sha256(&self.server.cert)
    }

    /// Whether the program issuing certificate is a renewed one: the first is valid from the root's own start.
    #[must_use]
    pub fn is_renewed(&self) -> bool {
        let start = |cert: &Certificate| {
            cert.tbs_certificate()
                .validity()
                .not_before
                .to_system_time()
        };
        start(&self.program.cert) > start(&self.root.cert)
    }

    /// Whether [`Authority::renew`] would renew at `now`: less than [`ISSUER_RENEW_LEFT`] is left on an issuing
    /// certificate (or it has ended) and a new one would end later (the root's own end caps it), or one is not valid
    /// yet while the root is.
    #[must_use]
    pub fn renewal_due(&self, now: SystemTime) -> bool {
        let early = |issuer: &Issuer| {
            matches!(
                unexpired(&issuer.cert, issuer.what, now),
                Err(AuthorityError::NotYetValid { .. })
            )
        };
        if early(&self.program) || early(&self.server) {
            return unexpired(&self.root.cert, self.root.what, now).is_ok();
        }
        let end = self.issuing_not_after();
        end.duration_since(now)
            .map_or(true, |left| left < ISSUER_RENEW_LEFT)
            && end + Duration::from_secs(1) < not_after(&self.root.cert)
    }

    /// The authority with both issuing certificates signed again by the root at `now`: same keys and subjects, a
    /// new serial, a validity of [`ISSUER_LIFE`] cut to the root's `notAfter`.
    ///
    /// # Errors
    /// [`AuthorityError::Expired`] when the root has ended; [`AuthorityError::Build`] when a certificate cannot be
    /// built.
    fn recertified(&self, now: SystemTime) -> Result<Self, AuthorityError> {
        unexpired(&self.root.cert, self.root.what, now)?;
        let life = not_after(&self.root.cert)
            .duration_since(now)
            .map_or(Duration::ZERO, |left| left.min(ISSUER_LIFE));
        let again = |old: &Issuer, eku: ObjectIdentifier| -> Result<Issuer, AuthorityError> {
            let (cert, pem) = sign(
                Profile {
                    subject: old.cert.tbs_certificate().subject().clone(),
                    issuer: self.root.cert.tbs_certificate().subject().clone(),
                    kind: Kind::Issuing(eku),
                },
                &spki(&old.key)?,
                &self.root.key,
                now,
                life,
            )?;
            Ok(Issuer {
                what: old.what,
                key: old.key.clone(),
                cert,
                pem,
            })
        };
        Ok(Self {
            install: self.install.clone(),
            root: Issuer {
                what: self.root.what,
                key: self.root.key.clone(),
                cert: self.root.cert.clone(),
                pem: self.root.pem.clone(),
            },
            program: again(&self.program, ID_KP_CLIENT_AUTH)?,
            server: again(&self.server, ID_KP_SERVER_AUTH)?,
        })
    }

    /// The install's authority in `dir`, its issuing certificates' validity not checked: refused when its root is not
    /// `root_sha256`.
    fn open_own(
        dir: &Path,
        install: &str,
        root_sha256: &str,
        now: SystemTime,
    ) -> Result<Self, AuthorityError> {
        let found = Self::open_with(dir, install, now, false)?;
        let root = found.root_sha256()?;
        if root == root_sha256 {
            Ok(found)
        } else {
            Err(AuthorityError::OtherRoot {
                path: dir.join(KEYS_FILE),
                expected: root_sha256.to_owned(),
                found: root,
            })
        }
    }

    /// Whether [`Authority::renew`] with the same arguments would sign now. It writes nothing and takes no lock: a
    /// caller that does not trust its clock asks this first.
    ///
    /// # Errors
    /// As [`Authority::renew`]'s read.
    pub fn renewal_pending(
        dir: &Path,
        install: &str,
        root_sha256: &str,
        now: SystemTime,
    ) -> Result<bool, AuthorityError> {
        Ok(Self::open_own(dir, install, root_sha256, now)?.renewal_due(now))
    }

    /// The authority in `dir`, renewed there first when [due](Authority::renewal_due); with it, when this call
    /// renewed it, the end the replaced issuing certificates had. `root_sha256` is the install's own root
    /// fingerprint: another authority is refused before anything is written. Unlike [`Authority::open`], an issuing
    /// certificate that has ended or is not valid yet is no refusal here (the root renews it); such a root is. Never
    /// makes an authority. Waits at most `wait` for another renewal, so it must not run on an async thread.
    ///
    /// # Errors
    /// As [`Authority::open`] (but for an issuing certificate's validity); [`AuthorityError::OtherRoot`] when the file
    /// is not `root_sha256`'s; [`AuthorityError::Io`] when the lock, the new file or its rename fails (the old file is
    /// then still in place), or when the rename cannot be synced (the new one is in place, and the next call finds
    /// it).
    pub fn renew(
        dir: &Path,
        install: &str,
        root_sha256: &str,
        now: SystemTime,
        wait: Duration,
    ) -> Result<(Self, Option<SystemTime>), AuthorityError> {
        let open = || Self::open_own(dir, install, root_sha256, now);
        let found = open()?;
        if !found.renewal_due(now) {
            return found.unrenewed(now);
        }
        let _lock = DirLock::take(dir, wait)?;
        // Read again under the lock: another process may have renewed it while this one waited.
        let found = open()?;
        if !found.renewal_due(now) {
            return found.unrenewed(now);
        }
        remove_stale_temps(dir, TEMP_PREFIX, now);
        let renewed = found.recertified(now)?;
        let temp = renewed.write_temp(dir)?;
        let file = dir.join(KEYS_FILE);
        // A rename over the file: the same keys under new certificates, so a reader sees one or the other whole.
        if let Err(source) = fs::rename(&temp, &file) {
            let _removed = fs::remove_file(&temp);
            return Err(AuthorityError::Io { path: file, source });
        }
        sync_dir_and_parent(dir)?;
        Ok((renewed, Some(found.issuing_not_after())))
    }

    /// The authority as found, refused when an issuing certificate has ended (as [`Authority::open`] does).
    fn unrenewed(self, now: SystemTime) -> Result<(Self, Option<SystemTime>), AuthorityError> {
        unexpired(&self.program.cert, self.program.what, now)?;
        unexpired(&self.server.cert, self.server.what, now)?;
        Ok((self, None))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    use super::super::tests::{INSTALL, member_takes, platformd_takes, scratch};
    use super::super::{
        Authority, AuthorityError, ISSUER_LIFE, KEYS_FILE, ProgramCertificate, ROOT_LIFE, not_after,
    };
    use super::{DirLock, ISSUER_RENEW_LEFT, LOCK_FILE, LOCK_WAIT};

    type Res = Result<(), Box<dyn std::error::Error>>;

    const DAY: Duration = Duration::from_secs(24 * 3600);

    #[test]
    fn a_renewal_keeps_every_member_and_platformd_trusting_across_the_switch() -> Res {
        let (_held, dir) = scratch("renew")?;
        let start = SystemTime::now();
        let (old, made) = Authority::load_or_create(&dir, INSTALL, start)?;
        let root = old.root_sha256()?;
        assert!(made);
        // A member started before the renewal keeps its anchor and its server leaf.
        let anchor = old.member_trust("statements")?.program_ca_pem;
        let near = start + ISSUER_LIFE - 10 * DAY;
        let member_leaf =
            old.issue_member_server("m0", &crate::authority::ListenerNames::default(), near)?;
        let before_leaf = old.issue_program("statements", near)?;

        assert!(!old.renewal_due(start));
        assert!(old.renewal_due(near));
        let (renewed, did) = Authority::renew(&dir, INSTALL, &root, near, LOCK_WAIT)?;
        assert_eq!(did, Some(old.issuing_not_after()));
        assert!(renewed.is_renewed() && !old.is_renewed());
        assert_ne!(renewed.server_ca_sha256()?, old.server_ca_sha256()?);
        assert_eq!(
            renewed.root_sha256()?,
            old.root_sha256()?,
            "the root is kept"
        );
        assert_ne!(renewed.program_ca_pem(), old.program_ca_pem());
        // The program TLS listener tells a renewal from a new key by this: its connections stay open.
        assert_eq!(renewed.program_key_sha256()?, old.program_key_sha256()?);
        assert!(renewed.issuers_not_after() > old.issuers_not_after() + 300 * DAY);
        assert!(!renewed.renewal_due(near));

        // Before and after the old issuing certificates end.
        let after_old_end = start + ISSUER_LIFE + DAY;
        let fresh = renewed.issue_program("statements", after_old_end)?;
        assert!(
            member_takes(&anchor, &fresh, after_old_end)?,
            "old anchor, new leaf"
        );
        assert!(member_takes(
            &anchor,
            &renewed.issue_program("statements", near)?,
            near
        )?);
        assert!(
            member_takes(&anchor, &before_leaf, near)?,
            "old anchor, old leaf"
        );
        assert!(member_takes(
            &renewed.member_trust("statements")?.program_ca_pem,
            &before_leaf,
            near
        )?);
        assert!(platformd_takes(old.root_pem(), &member_leaf, "m0", near)?);
        let new_member = renewed.issue_member_server(
            "m0",
            &crate::authority::ListenerNames::default(),
            after_old_end,
        )?;
        assert!(platformd_takes(
            old.root_pem(),
            &new_member,
            "m0",
            after_old_end
        )?);
        // A member's server leaf is still never a client.
        assert!(!member_takes(&anchor, &new_member, after_old_end)?);

        // The file holds the renewed authority; a second call is not due and changes nothing.
        let read = Authority::open(&dir, INSTALL, after_old_end)?;
        assert_eq!(read.program_ca_pem(), renewed.program_ca_pem());
        let (again, did) = Authority::renew(&dir, INSTALL, &root, after_old_end, LOCK_WAIT)?;
        assert!(did.is_none());
        assert_eq!(again.program_ca_pem(), renewed.program_ca_pem());
        Ok(())
    }

    #[test]
    fn an_ended_issuing_certificate_is_renewed_but_refused_by_open() -> Res {
        let (_held, dir) = scratch("ended")?;
        let start = SystemTime::now();
        let (old, _) = Authority::load_or_create(&dir, INSTALL, start)?;
        let root = old.root_sha256()?;
        let later = start + ISSUER_LIFE + 40 * DAY;
        assert!(matches!(
            Authority::open(&dir, INSTALL, later),
            Err(AuthorityError::Expired { .. })
        ));
        let (renewed, did) = Authority::renew(&dir, INSTALL, &root, later, LOCK_WAIT)?;
        assert!(did.is_some());
        assert_eq!(renewed.root_sha256()?, old.root_sha256()?);
        let read = Authority::open(&dir, INSTALL, later)?;
        assert!(read.issuers_not_after() > later + 300 * DAY);
        Ok(())
    }

    #[test]
    fn issuers_signed_by_a_clock_ahead_are_signed_again_from_the_corrected_one() -> Res {
        // A year ahead, and so far ahead that the issuers were cut to the root's end.
        for ahead in [ISSUER_LIFE, ROOT_LIFE - 100 * DAY] {
            let (_held, dir) = scratch("ahead")?;
            let start = SystemTime::now();
            let (old, _) = Authority::load_or_create(&dir, INSTALL, start)?;
            let root = old.root_sha256()?;
            let (_, did) = Authority::renew(&dir, INSTALL, &root, start + ahead, LOCK_WAIT)?;
            assert!(did.is_some());

            let corrected = start + DAY;
            let refused = Authority::open(&dir, INSTALL, corrected);
            assert!(
                matches!(&refused, Err(e @ AuthorityError::NotYetValid { .. }) if e.is_renewable_issuer()),
                "{refused:?}"
            );
            assert!(Authority::renewal_pending(&dir, INSTALL, &root, corrected)?);
            let (renewed, did) = Authority::renew(&dir, INSTALL, &root, corrected, LOCK_WAIT)?;
            assert!(did.is_some());
            assert_eq!(renewed.root_sha256()?, root);
            assert!(!Authority::renewal_pending(
                &dir, INSTALL, &root, corrected
            )?);
            assert_eq!(
                Authority::open(&dir, INSTALL, corrected)?.program_ca_pem(),
                renewed.program_ca_pem()
            );

            // Before the root's own start nothing is due, and the root is the refusal.
            let before = start - DAY;
            assert!(!renewed.renewal_due(before));
            let refused = Authority::renew(&dir, INSTALL, &root, before, LOCK_WAIT);
            assert!(
                matches!(&refused, Err(e @ AuthorityError::NotYetValid { .. }) if !e.is_renewable_issuer()),
                "{refused:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn the_root_caps_a_renewal_and_an_ended_root_is_refused() -> Res {
        let start = SystemTime::now();
        let authority = Authority::create(INSTALL, start)?;
        let root_end = not_after(&authority.root.cert);
        // Near the root's end a renewal ends with the root, and then is no longer due.
        let near_root = root_end - 10 * DAY;
        let capped = authority.recertified(near_root)?;
        assert!(capped.issuing_not_after() <= root_end);
        assert!(!capped.renewal_due(near_root));
        assert!(matches!(
            authority.recertified(start + ROOT_LIFE + DAY),
            Err(AuthorityError::Expired { what: "root", .. })
        ));
        Ok(())
    }

    #[test]
    fn renew_never_makes_an_authority_and_leaves_no_temp_on_success() -> Res {
        let (_held, dir) = scratch("none")?;
        assert!(matches!(
            Authority::renew(&dir, INSTALL, "none", SystemTime::now(), LOCK_WAIT),
            Err(AuthorityError::Missing { .. })
        ));
        assert!(!dir.exists());
        let start = SystemTime::now();
        let root = Authority::load_or_create(&dir, INSTALL, start)?
            .0
            .root_sha256()?;
        let (_renewed, did) = Authority::renew(
            &dir,
            INSTALL,
            &root,
            start + ISSUER_LIFE - ISSUER_RENEW_LEFT / 2,
            LOCK_WAIT,
        )?;
        assert!(did.is_some());
        let mut names: Vec<String> = std::fs::read_dir(&dir)?
            .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
            .collect::<Result<_, _>>()?;
        names.sort();
        assert_eq!(names, [LOCK_FILE, KEYS_FILE]);
        Ok(())
    }

    #[test]
    fn two_renewals_at_once_make_one() -> Res {
        let (_held, dir) = scratch("twice")?;
        let start = SystemTime::now();
        let root = Authority::load_or_create(&dir, INSTALL, start)?
            .0
            .root_sha256()?;
        let near = start + ISSUER_LIFE - DAY;
        let gate = std::sync::Barrier::new(4);
        let runs = std::thread::scope(|scope| {
            let each: Vec<_> = (0..4)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        let (authority, did) =
                            Authority::renew(&dir, INSTALL, &root, near, LOCK_WAIT)?;
                        Ok::<_, AuthorityError>((authority.program_ca_sha256()?, did))
                    })
                })
                .collect();
            each.into_iter()
                .map(|run| run.join().map_err(|_| "a renewal panicked"))
                .collect::<Result<Vec<_>, _>>()
        })?;
        let runs = runs.into_iter().collect::<Result<Vec<_>, _>>()?;
        assert_eq!(runs.iter().filter(|(_, did)| did.is_some()).count(), 1);
        let kept = Authority::open(&dir, INSTALL, near)?.program_ca_sha256()?;
        assert!(runs.iter().all(|(sha, _)| *sha == kept), "{runs:?}");
        Ok(())
    }

    #[test]
    fn a_held_lock_ends_the_wait_and_leaves_the_authority() -> Res {
        let (_held, dir) = scratch("held")?;
        let start = SystemTime::now();
        let (old, _) = Authority::load_or_create(&dir, INSTALL, start)?;
        let root = old.root_sha256()?;
        let near = start + ISSUER_LIFE - DAY;
        let lock = DirLock::take(&dir, Duration::ZERO)?;
        let refused = Authority::renew(&dir, INSTALL, &root, near, Duration::from_millis(120));
        assert!(
            matches!(&refused, Err(AuthorityError::Io { source, .. }) if source.kind() == std::io::ErrorKind::TimedOut),
            "{refused:?}"
        );
        assert_eq!(
            Authority::open(&dir, INSTALL, near)?.program_ca_pem(),
            old.program_ca_pem()
        );
        drop(lock);
        assert!(
            Authority::renew(&dir, INSTALL, &root, near, Duration::ZERO)?
                .1
                .is_some()
        );
        Ok(())
    }

    #[test]
    fn a_directory_that_takes_no_lock_fails_only_when_a_renewal_is_due() -> Res {
        let (_held, dir) = scratch("no-lock")?;
        let start = SystemTime::now();
        let root = Authority::load_or_create(&dir, INSTALL, start)?
            .0
            .root_sha256()?;
        // Stands in for a read-only mount (the tests may run as root, which no mode stops).
        std::fs::create_dir(dir.join(LOCK_FILE))?;
        assert!(
            Authority::renew(&dir, INSTALL, &root, start, LOCK_WAIT)?
                .1
                .is_none()
        );
        assert!(matches!(
            Authority::renew(&dir, INSTALL, &root, start + ISSUER_LIFE - DAY, LOCK_WAIT),
            Err(AuthorityError::Io { .. })
        ));
        Ok(())
    }

    #[test]
    fn another_authority_in_the_directory_is_refused_and_not_written() -> Res {
        let (_held, dir) = scratch("other-root")?;
        let start = SystemTime::now();
        let _made = Authority::load_or_create(&dir, INSTALL, start)?;
        let before = std::fs::read(dir.join(KEYS_FILE))?;
        let expected = Authority::create(INSTALL, start)?.root_sha256()?;
        let refused = Authority::renew(
            &dir,
            INSTALL,
            &expected,
            start + ISSUER_LIFE - DAY,
            LOCK_WAIT,
        );
        assert!(
            matches!(&refused, Err(AuthorityError::OtherRoot { .. })),
            "{refused:?}"
        );
        assert_eq!(std::fs::read(dir.join(KEYS_FILE))?, before);
        assert!(!dir.join(LOCK_FILE).exists());
        Ok(())
    }

    #[test]
    fn a_held_program_certificate_takes_the_renewed_authority() -> Res {
        let start = SystemTime::now();
        let old = Arc::new(Authority::create(INSTALL, start)?);
        let anchor = old.member_trust("statements")?.program_ca_pem;
        let near = start + ISSUER_LIFE - DAY;
        let held = ProgramCertificate::new(Arc::clone(&old), "statements", near)?;
        let renewed = Arc::new(old.recertified(near)?);
        held.adopt(Arc::clone(&renewed), near)?;
        assert!(Arc::ptr_eq(&held.authority(), &renewed));
        // The pair is the renewed issuer's at once, and the old issuer's end no longer stops it.
        assert!(
            held.current(near)?
                .chain_pem
                .contains(renewed.program_ca_pem())
        );
        let after = start + ISSUER_LIFE + DAY;
        assert!(member_takes(&anchor, &held.current(after)?, after)?);

        // An authority that issues nothing now leaves the held one.
        let ended = Arc::new(Authority::create(INSTALL, start)?);
        assert!(held.adopt(ended, after).is_err());
        assert!(Arc::ptr_eq(&held.authority(), &renewed));
        Ok(())
    }
}
