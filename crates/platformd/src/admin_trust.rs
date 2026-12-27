// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Which program certificate a member takes, for callers that hold its id alone ([`RecordedTrust`]), and the start's
//! line about the members that still take the statements certificate ([`warn_old_members`]).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use krishiv_platform_computes::backend::MemberId;
use krishiv_platform_engine_client::TlsMaterial;
use krishiv_platform_store::{Store, StoreError};
use krishiv_platform_types::AdminTrust;
use uuid::Uuid;

use crate::compute_specs::admin_tls;
use crate::install_authority::ProgramCertificates;
use crate::log_text::error_text;
use crate::member_admin::recorded_trust;
use crate::serve::log;

/// The members kept before all are read again. With more live members than this, most probes read their row first: one
/// lookup by primary key each.
const KEPT: usize = 4096;

/// The recorded trust of members, read once each: a member's row has it from its insert and it never changes.
pub(crate) struct RecordedTrust {
    store: Store,
    known: Mutex<HashMap<MemberId, Option<AdminTrust>>>,
}

impl RecordedTrust {
    /// Over the member rows of `store`.
    pub(crate) fn new(store: Store) -> Self {
        Self {
            store,
            known: Mutex::new(HashMap::new()),
        }
    }

    /// What `member`'s row records (`Some(None)`: a member from before the record). `None` when that is not known: no
    /// row, a failed read or a word of another version; the next call reads again.
    pub(crate) async fn of(&self, member: MemberId) -> Option<Option<AdminTrust>> {
        if let Some(trust) = self
            .known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&member)
        {
            return Some(*trust);
        }
        let trust = match self.read(member).await {
            Ok(trust) => trust?,
            Err(e) => {
                log("member_trust", &format!("member {member}: {e}"));
                return None;
            }
        };
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= KEPT {
            known.clear();
        }
        known.insert(member, trust);
        Some(trust)
    }

    /// The TLS material for `member`'s admin service, from what its row records. `None` when that is not known or the
    /// certificate cannot be renewed: a probe then leaves the member unreported, so it keeps its state.
    pub(crate) async fn tls(
        &self,
        certificates: &ProgramCertificates,
        member: MemberId,
    ) -> Option<TlsMaterial> {
        let trust = self.of(member).await?;
        admin_tls(certificates, trust, member).ok()
    }

    async fn read(&self, member: MemberId) -> Result<Option<Option<AdminTrust>>, String> {
        let row = self.word(member).await.map_err(|e| error_text(&e))?;
        row.map(|word| recorded_trust(word.as_deref())).transpose()
    }

    async fn word(&self, member: MemberId) -> Result<Option<Option<String>>, StoreError> {
        let mut tx = self.store.cross_organization().await?;
        let word = sqlx::query_scalar("SELECT admin_trust FROM compute_members WHERE id = $1")
            .bind(member.0)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(word)
    }
}

/// The live members without a record, as `(compute, member)`.
async fn old_members(store: &Store) -> Result<Vec<(Uuid, Uuid)>, StoreError> {
    let mut tx = store.cross_organization().await?;
    let members = sqlx::query_as(
        "SELECT compute_id, id FROM compute_members \
         WHERE admin_trust IS NULL AND state NOT IN ('stopped', 'failed') ORDER BY compute_id, id",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(members)
}

/// Logs, in one line, the live members that take the statements certificate on their admin service; nothing when there
/// are none.
pub(crate) async fn warn_old_members(store: &Store) {
    match old_members(store).await {
        Ok(members) => {
            if let Some(line) = old_members_line(&members) {
                log("member_trust", &line);
            }
        }
        Err(e) => log("member_trust", &error_text(&e)),
    }
}

fn old_members_line(members: &[(Uuid, Uuid)]) -> Option<String> {
    if members.is_empty() {
        return None;
    }
    let listed: Vec<String> = members
        .iter()
        .map(|(compute, member)| format!("compute {compute} member {member}"))
        .collect();
    Some(format!(
        "started before the manager certificate, so managed with the statements certificate until their compute is \
         restarted: {}",
        listed.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::sync::Arc;
    use std::time::SystemTime;

    use krishiv_platform_identity::authority::Authority;
    use krishiv_platform_testkit::TestDb;

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    /// One compute with a member per `(state, admin_trust)`; answers the compute and the members in that order.
    async fn members(
        db: &TestDb,
        rows: &[(&str, Option<&str>)],
    ) -> Result<(Uuid, Vec<Uuid>), Box<dyn Error>> {
        let (org, ws, compute) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = db.store.organization(org).await?;
        sqlx::query("INSERT INTO organizations (id, name, name_key) VALUES ($1, 'o', 'o')")
            .bind(org)
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO endpoint_labels (region, label) VALUES ('local', 'o')")
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO workspaces (org_id, id, name, name_key, endpoint_label, region) \
             VALUES ($1, $2, 'w', 'w', 'o', 'local')",
        )
        .bind(org)
        .bind(ws)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut tx = db.store.workspace(org, ws).await?;
        sqlx::query(
            "INSERT INTO computes (org_id, workspace_id, id, name, name_key, endpoint_label, kind, size, profile, \
             backend, spark_version, owner_principal, created_by) \
             VALUES ($1, $2, $3, 'etl', 'etl', 'abcdefghijklmnopqrstuvwxyz', 'shared', 'small', 'sql', 'local', \
             '4.1', $4, $4)",
        )
        .bind(org)
        .bind(ws)
        .bind(compute)
        .bind(Uuid::new_v4())
        .execute(&mut *tx)
        .await?;
        let mut ids = Vec::new();
        for (state, trust) in rows {
            let id = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO compute_members (org_id, workspace_id, id, compute_id, size, state, start_cause, \
                                              accepts_new, admin_trust) \
                 VALUES ($1, $2, $3, $4, 'small', $5, 'start', false, $6)",
            )
            .bind(org)
            .bind(ws)
            .bind(id)
            .bind(compute)
            .bind(*state)
            .bind(*trust)
            .execute(&mut *tx)
            .await?;
            ids.push(id);
        }
        tx.commit().await?;
        Ok((compute, ids))
    }

    #[tokio::test]
    async fn a_members_recorded_trust_is_read_and_a_missing_row_is_not_kept() -> TestResult {
        let db = TestDb::new().await?;
        let (_, ids) = members(
            &db,
            &[
                ("running", None),
                ("running", Some("both")),
                ("running", Some("manager")),
            ],
        )
        .await?;
        let trust = RecordedTrust::new(db.store.clone());
        let mut read = Vec::new();
        // Twice: from the rows, then as kept.
        for id in ids.iter().chain(&ids) {
            read.push(trust.of(MemberId(*id)).await);
        }
        let each = [
            Some(None),
            Some(Some(AdminTrust::Both)),
            Some(Some(AdminTrust::Manager)),
        ];
        assert_eq!(read, [each, each].concat());
        assert_eq!(trust.of(MemberId(Uuid::new_v4())).await, None);
        let kept = trust.known.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(kept.len(), ids.len());
        Ok(())
    }

    #[tokio::test]
    async fn the_probe_presents_the_certificate_the_row_records_and_none_without_a_row()
    -> TestResult {
        let db = TestDb::new().await?;
        let (_, ids) = members(
            &db,
            &[
                ("running", None),
                ("running", Some("both")),
                ("running", Some("manager")),
            ],
        )
        .await?;
        let now = SystemTime::now();
        let authority = Arc::new(Authority::create(&Uuid::new_v4().to_string(), now)?);
        let certificates = ProgramCertificates::new(authority, now)?;
        let statements = certificates.statements.current(now)?.chain_pem;
        let manager = certificates.manager.current(now)?.chain_pem;
        assert_ne!(statements, manager);
        let trust = RecordedTrust::new(db.store.clone());
        let mut presented = Vec::new();
        for id in &ids {
            let tls = trust.tls(&certificates, MemberId(*id)).await;
            presented.push(tls.map(|t| t.cert_pem));
        }
        assert_eq!(
            presented,
            [Some(statements), Some(manager.clone()), Some(manager)]
        );
        let missing = trust.tls(&certificates, MemberId(Uuid::new_v4())).await;
        assert!(missing.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn the_old_members_are_the_live_ones_without_a_record() -> TestResult {
        let db = TestDb::new().await?;
        let (compute, ids) = members(
            &db,
            &[
                ("running", None),
                ("draining", None),
                ("stopped", None),
                ("failed", None),
                ("running", Some("both")),
            ],
        )
        .await?;
        let live: Vec<_> = ids.iter().take(2).map(|id| (compute, *id)).collect();
        assert_eq!(old_members(&db.store).await?, live);
        Ok(())
    }

    #[test]
    fn an_unknown_trust_is_an_error_and_never_an_old_member() {
        assert_eq!(recorded_trust(None), Ok(None));
        assert_eq!(recorded_trust(Some("both")), Ok(Some(AdminTrust::Both)));
        assert!(recorded_trust(Some("statements")).is_err());
    }

    #[test]
    fn the_line_lists_each_old_member_and_is_absent_without_one() {
        assert_eq!(old_members_line(&[]), None);
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let line = old_members_line(&[(a, b), (a, a)]).unwrap_or_default();
        assert!(
            line.ends_with(&format!(
                "restarted: compute {a} member {b}, compute {a} member {a}"
            )),
            "{line}"
        );
    }
}
