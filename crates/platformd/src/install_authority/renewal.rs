// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The renewal of the install authority's issuing certificates as `serve` runs it (HQ1-2c).
//!
//! **When:** [`AuthorityRenewal`] is hourly housekeeping work, so one `platformd` of the install at a time asks for
//! it. Its step only wakes this process's [`InstallAuthority::keep`]: the lock wait and the file writes are on the
//! blocking pool, never inside the housekeeping transaction nor on a request's task. Reading the authority never
//! renews it.
//!
//! **Who sees it:** the renewing process hands the new certificates to every holder of its program certificate
//! ([`ProgramCertificate::adopt`](krishiv_platform_identity::authority::ProgramCertificate::adopt)); another process
//! on the same directory reads them within [`REFRESH_EVERY`]. The compute pass then finds each running member's
//! trust version changed and rewrites its files.
//!
//! **The record** ([`RENEW_ACTION`]) is written from the state, not from "this call renewed": whenever the
//! directory's program issuing certificate is a renewed one that no record names. A renewed one is valid from later
//! than the root: the first ones are signed with it, so neither a new install nor one upgraded to this release writes
//! a record at its first run. A stop between the rename and the
//! record is repaired at the next run, and two runs at once write one.
//!
//! **A wrong clock** would sign certificates nobody takes, so a due renewal is refused (`clock`) while this machine's
//! clock is more than [`CLOCK_BOUND`] from the database's. The housekeeping's `now` is this machine's clock too and
//! says nothing about it. When both run on one machine the two agree and the guard does not help: certificates
//! signed by a clock that was ahead are not valid once it is corrected, and [`InstallAuthority::keep`] signs them again
//! at its next read. It does not wait for the housekeeping work for that, whose next hour was set by the wrong clock
//! and may be as far away as that clock was ahead; so each read also renews issuing certificates that are near their
//! end.
//!
//! **A failure** is counted and logged at its first run, with the date until which everything still works. An
//! authority whose issuing certificates ended while `platformd` was down is renewed too; one whose root ended is not
//! (the install needs a new authority).

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_identity::authority::{Authority, AuthorityError, LOCK_WAIT, RENEW_ACTION};
use krishiv_platform_store::queue::housekeeping::{BoxFuture, Step, Work};
use krishiv_platform_store::records::audit::{
    AuditRecord, Object as AuditObject, Outcome as RecordOutcome, RecordTable,
};
use krishiv_platform_store::{CrossOrgTx, StoreError};
use tokio::sync::Notify;
use uuid::Uuid;

use super::{InstallAuthority, RENEW_WARNING, blocking, unix_seconds};
use crate::serve::{ServeError, log, step};

/// How often a process reads the directory for certificates another process renewed.
pub const REFRESH_EVERY: Duration = Duration::from_secs(600);

/// A renewal is signed only while this machine's clock and the database's are at most this far apart.
pub const CLOCK_BOUND: Duration = Duration::from_secs(3600);

/// The hourly work `install_authority.renewal`: it asks this process's [`InstallAuthority::keep`] to renew.
#[derive(Debug)]
pub struct AuthorityRenewal {
    asked: Arc<Notify>,
}

impl Work for AuthorityRenewal {
    fn name(&self) -> &'static str {
        "install_authority.renewal"
    }

    fn period(&self) -> SignedDuration {
        SignedDuration::from_hours(1)
    }

    fn runs_while_held(&self) -> bool {
        true
    }

    fn run<'a>(
        &'a self,
        _tx: &'a mut CrossOrgTx,
        _now: Timestamp,
    ) -> BoxFuture<'a, Result<Step, StoreError>> {
        Box::pin(async move {
            self.asked.notify_one();
            Ok(Step::Done)
        })
    }
}

/// Why a renewal failed, as the metric's `result` has it.
fn reason(e: &ServeError) -> &'static str {
    match e {
        ServeError::Authority(e) => match e {
            AuthorityError::Io { source, .. } if source.kind() == std::io::ErrorKind::TimedOut => {
                "lock_timeout"
            }
            AuthorityError::Io { .. } => "io",
            AuthorityError::Corrupt { .. } | AuthorityError::Open { .. } => "unreadable",
            AuthorityError::Missing { .. } => "missing",
            AuthorityError::OtherRoot { .. } => "mismatch",
            AuthorityError::Expired { .. } => "expired",
            AuthorityError::NotYetValid { .. } => "not_yet_valid",
            AuthorityError::Build(_)
            | AuthorityError::ListenerName { .. }
            | AuthorityError::NotIssuable { .. } => "build",
        },
        ServeError::AuthorityMismatch { .. } => "mismatch",
        ServeError::AuthorityClock { .. } => "clock",
        ServeError::AuthorityRecord(_) => "record",
        ServeError::Store(_) | ServeError::Timeout(_) => "store",
        _ => "internal",
    }
}

/// How far apart two clocks are, whichever is ahead.
fn clock_off(one: SystemTime, other: SystemTime) -> Duration {
    one.duration_since(other).unwrap_or_else(|e| e.duration())
}

impl InstallAuthority {
    /// The housekeeping work that asks for this authority's renewal.
    #[must_use]
    pub fn renewal_work(&self) -> Arc<dyn Work> {
        Arc::new(AuthorityRenewal {
            asked: Arc::clone(&self.asked),
        })
    }

    /// Asks [`InstallAuthority::keep`] for a renewal: now, or as it begins.
    pub fn ask_renewal(&self) {
        self.asked.notify_one();
    }

    /// Renews when asked and reads the directory every [`REFRESH_EVERY`] ([`InstallAuthority::refresh_reported`]),
    /// until `stop`. A stop during a renewal leaves the file whole; its record is written at the next run.
    pub async fn keep(&self, stop: impl Future<Output = ()> + Send) {
        let work = async {
            let mut tick = tokio::time::interval(REFRESH_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            tick.tick().await;
            loop {
                tokio::select! {
                    () = self.asked.notified() => self.renew_reported(LOCK_WAIT).await,
                    _ = tick.tick() => self.refresh_reported(LOCK_WAIT).await,
                }
            }
        };
        tokio::select! {
            () = stop => {}
            () = work => {}
        }
    }

    /// [`InstallAuthority::refresh`], a failure logged. It renews when the issuing certificates read are due for it,
    /// have ended or are not valid yet, and when no authority is held (the start may have found such ones).
    pub async fn refresh_reported(&self, wait: Duration) {
        match self.refresh().await {
            Ok(()) => {
                // What the read left in use. The hourly work asks for a due renewal too; the directory's lock makes
                // the second of them find nothing to do.
                let due = self
                    .certificates
                    .lock()
                    .await
                    .as_ref()
                    .is_none_or(|held| held.authority().renewal_due(SystemTime::now()));
                if due {
                    self.renew_reported(wait).await;
                }
            }
            Err(ServeError::Authority(e)) if e.is_renewable_issuer() => {
                log("install_authority", &format!("{e}; it is renewed now"));
                self.renew_reported(wait).await;
            }
            Err(e) => log("install_authority_refresh_failed", &e.to_string()),
        }
    }

    /// [`InstallAuthority::renew`], a failure counted and logged.
    pub async fn renew_reported(&self, wait: Duration) {
        let Err(e) = self.renew(wait).await else {
            return;
        };
        let reason = reason(&e);
        self.metrics.install_authority_renewal_failed(reason);
        if matches!(e, ServeError::AuthorityRecord(_)) {
            log(
                "install_authority_record_failed",
                &format!("{e}; written at the next renewal run"),
            );
            return;
        }
        let until = match &*self.certificates.lock().await {
            Some(held) => format!(
                "everything works until {} (unix seconds), then no compute member starts",
                unix_seconds(held.authority().issuers_not_after())
            ),
            None => "no authority is held, so no compute member starts".to_owned(),
        };
        log(
            "install_authority_renewal_failed",
            &format!("{reason}: {e}; {until}; tried again within the hour"),
        );
    }

    /// Renews the issuing certificates when due, gives the directory's authority to the holders of the program
    /// certificates and writes the record the state asks for. Nothing before `init`, nor before the install keeps
    /// an authority.
    ///
    /// # Errors
    /// [`ServeError::Authority`] when the authority cannot be read, locked (within `wait`) or written, or is not the
    /// install's; [`ServeError::AuthorityClock`] when a renewal is due and this machine's clock is not the database's;
    /// [`ServeError::Store`] or [`ServeError::Timeout`] when a read fails; [`ServeError::AuthorityRecord`] when only
    /// the record does.
    pub async fn renew(&self, wait: Duration) -> Result<(), ServeError> {
        self.renew_at(SystemTime::now(), wait).await
    }

    /// [`InstallAuthority::renew`] with this machine's clock at `now`.
    ///
    /// # Errors
    /// As [`InstallAuthority::renew`].
    pub async fn renew_at(&self, now: SystemTime, wait: Duration) -> Result<(), ServeError> {
        let database = step("the database's clock", self.store.database_now()).await?;
        let off = clock_off(now, database.into());
        let Some(kept) = self.kept().await? else {
            return Ok(());
        };
        let Some(root) = kept.recorded.flatten() else {
            return Ok(());
        };
        let expected = root.clone();
        let (authority, replaced) = blocking(&self.dir, &kept.install, move |dir, install| {
            if off > CLOCK_BOUND && Authority::renewal_pending(dir, install, &expected, now)? {
                return Ok(None);
            }
            Authority::renew(dir, install, &expected, now, wait).map(Some)
        })
        .await?
        .ok_or(ServeError::AuthorityClock { off })?;
        if replaced.is_some() {
            log(
                "install_authority",
                &format!(
                    "renewed: the issuing certificates end at {} (unix seconds)",
                    unix_seconds(authority.issuing_not_after())
                ),
            );
        }
        let authority = Arc::new(authority);
        let held_end = self.adopt(&authority, now).await?;
        if authority.is_renewed() {
            self.record_renewal(&kept.install, &root, &authority, replaced.or(held_end))
                .await
                .map_err(|e| ServeError::AuthorityRecord(Box::new(e)))?;
        }
        let end = authority.issuers_not_after();
        if end
            .duration_since(now)
            .map_or(true, |left| left < RENEW_WARNING)
        {
            // Renewal did all it can: only the root's own end is this near after it.
            log(
                "install_authority",
                &format!(
                    "expires: the root certificate ends at {} (unix seconds) and cannot be renewed; the install \
                     needs a new authority before then",
                    unix_seconds(end)
                ),
            );
        }
        Ok(())
    }

    /// Reads the directory and gives a renewed authority to the holders of the program certificates. Nothing before
    /// the first [`InstallAuthority::certificates`].
    ///
    /// # Errors
    /// [`ServeError::Authority`] when the authority cannot be read; [`ServeError::AuthorityMismatch`] when it is
    /// another one than the one held.
    pub async fn refresh(&self) -> Result<(), ServeError> {
        let Some(held) = self.certificates.lock().await.clone() else {
            return Ok(());
        };
        let held = held.authority();
        let authority = blocking(&self.dir, held.install(), |dir, install| {
            Authority::open(dir, install, SystemTime::now())
        })
        .await?;
        let (recorded, found) = (held.root_sha256()?, authority.root_sha256()?);
        if recorded != found {
            return Err(ServeError::AuthorityMismatch {
                dir: self.dir.clone(),
                recorded,
                found,
            });
        }
        self.adopt(&Arc::new(authority), SystemTime::now()).await?;
        Ok(())
    }

    /// Gives `authority` (the install's, its root checked) to the holders of the program certificates when its issuing
    /// certificate is not the one they hold; then the end the held issuing certificates had.
    async fn adopt(
        &self,
        authority: &Arc<Authority>,
        now: SystemTime,
    ) -> Result<Option<SystemTime>, ServeError> {
        self.metrics
            .install_authority_not_after(unix_seconds(authority.issuers_not_after()));
        let cached = self.certificates.lock().await;
        let Some(certificates) = &*cached else {
            return Ok(None);
        };
        let held = certificates.authority();
        if held.program_ca_sha256()? == authority.program_ca_sha256()? {
            return Ok(None);
        }
        certificates.adopt(authority, now)?;
        self.renewed.send_modify(|n| *n = n.wrapping_add(1));
        log("install_authority", "the renewed certificates are in use");
        Ok(Some(held.issuing_not_after()))
    }

    /// The record of the renewal `authority` carries, unless one names it already. `previous` is the end of the
    /// certificates it replaced; after a stop between the rename and the record nothing knows it, and the record
    /// leaves it out.
    async fn record_renewal(
        &self,
        install: &str,
        root: &str,
        authority: &Authority,
        previous: Option<SystemTime>,
    ) -> Result<(), ServeError> {
        let program = authority.program_ca_sha256()?;
        let server = authority.server_ca_sha256()?;
        let time = |at: SystemTime| {
            Timestamp::try_from(at)
                .map(|at| at.to_string())
                .map_err(|e| ServeError::Serve(std::io::Error::other(e)))
        };
        let not_after = time(authority.issuing_not_after())?;
        let previous = previous.map(time).transpose()?;
        let mut details = vec![
            ("root_sha256", root),
            ("program_ca_sha256", program.as_str()),
            ("server_ca_sha256", server.as_str()),
            ("not_after", not_after.as_str()),
        ];
        if let Some(previous) = &previous {
            details.push(("previous_not_after", previous.as_str()));
        }
        let mut record = AuditRecord::new(
            Uuid::new_v4(),
            RecordTable::Organization,
            RENEW_ACTION,
            RecordOutcome::Allowed,
        );
        record.object = Some(AuditObject {
            kind: "install_authority",
            id: Some(install),
            name: None,
        });
        record.details = &details;
        step(
            "the install authority's renewal record",
            self.store.record_install_renewal(&program, &record),
        )
        .await?;
        Ok(())
    }
}
