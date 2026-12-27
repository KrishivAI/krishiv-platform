// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The way to a member's admin service with the program certificate its row says it takes ([`member_client`]), and the
//! compute routes' side of it ([`InstallMembers`]).

use std::sync::Arc;

use krishiv_platform_computes::backend::{BackendRef, MemberId};
use krishiv_platform_computes::compute_api::{AdminMember, MemberAdmin};
use krishiv_platform_engine_client::{AdminClient, TlsMaterial};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use krishiv_platform_types::AdminTrust;
use serde_json::Value;
use uuid::Uuid;

use crate::compute_specs::{admin_address, admin_tls};
use crate::install_authority::InstallAuthority;
use crate::serve::log;

/// A client of the admin service of the member `id`, whose row records `admin_trust`. It connects at its first call. A
/// word this version does not know is an error, never a guess.
pub(crate) async fn member_client(
    authority: &InstallAuthority,
    id: Uuid,
    address: Option<&str>,
    backend_ref: Option<&Value>,
    admin_trust: Option<&str>,
) -> Result<AdminClient, String> {
    let tls = member_tls(authority, id, admin_trust).await?;
    let backend_ref = backend_ref
        .and_then(Value::as_object)
        .map(|fields| BackendRef::from_object(fields.clone()));
    let address = admin_address(address, backend_ref.as_ref()).map_err(|e| e.to_string())?;
    AdminClient::connect_lazy(&address, Some(&tls)).map_err(|e| e.to_string())
}

/// The TLS material [`member_client`] connects with.
async fn member_tls(
    authority: &InstallAuthority,
    id: Uuid,
    admin_trust: Option<&str>,
) -> Result<TlsMaterial, String> {
    let trust = recorded_trust(admin_trust)?;
    let certificates = authority
        .certificates()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no program certificates")?;
    admin_tls(&certificates, trust, MemberId(id)).map_err(|e| e.to_string())
}

/// The program certificates a member takes, from the word of its row; `None` when the row has none.
pub(crate) fn recorded_trust(word: Option<&str>) -> Result<Option<AdminTrust>, String> {
    word.map(|w| AdminTrust::parse(w).ok_or_else(|| format!("admin_trust {w:?} is not known")))
        .transpose()
}

/// [`MemberAdmin`] over the install authority.
#[derive(Debug)]
pub(crate) struct InstallMembers(Arc<InstallAuthority>);

impl InstallMembers {
    /// Over `authority`'s program certificates.
    pub(crate) fn new(authority: Arc<InstallAuthority>) -> Self {
        Self(authority)
    }
}

impl MemberAdmin for InstallMembers {
    fn client<'a>(&'a self, member: &'a AdminMember) -> BoxFuture<'a, Option<AdminClient>> {
        Box::pin(async move {
            member_client(
                &self.0,
                member.id,
                member.address.as_deref(),
                member.backend_ref.as_ref(),
                member.admin_trust.as_deref(),
            )
            .await
            .map_err(|e| log("member_admin", &format!("member {}: {e}", member.id)))
            .ok()
        })
    }

    /// The install authority's root alone: no install accepts router trust roots yet (`router.md` section 8).
    fn trust_roots(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            match self.0.statements_certificate().await {
                Ok(certificate) => certificate.map(|c| c.authority().root_pem().to_owned()),
                Err(e) => {
                    log("trust_roots", &e.to_string());
                    None
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::time::SystemTime;

    use krishiv_platform_store::install::init_identity;
    use krishiv_platform_telemetry::metrics::Metrics;
    use krishiv_platform_testkit::TestDb;
    use serde_json::json;

    use super::*;

    #[tokio::test]
    async fn a_member_is_called_with_the_certificate_its_row_records() -> Result<(), Box<dyn Error>>
    {
        let db = TestDb::new().await?;
        let mut tx = db.store.cross_organization().await?;
        init_identity(&mut tx, Uuid::new_v4(), Some("eu-1"), None).await?;
        tx.commit().await?;
        let base = tempfile::tempdir()?;
        let authority = InstallAuthority::new(
            db.store.clone(),
            base.path().join("authority"),
            Arc::new(Metrics::new()),
        );
        let held = authority.certificates().await?.ok_or("no certificates")?;
        let now = SystemTime::now();
        let statements = held.statements.current(now)?.chain_pem;
        let manager = held.manager.current(now)?.chain_pem;
        assert_ne!(statements, manager);

        let id = Uuid::new_v4();
        let reference = json!({"admin_port": 1});
        for (word, certificate) in [
            (None, Some(&statements)),
            (Some("both"), Some(&manager)),
            (Some("manager"), Some(&manager)),
            (Some("statements"), None),
        ] {
            let tls = member_tls(&authority, id, word).await;
            assert_eq!(
                tls.ok().map(|t| t.cert_pem).as_ref(),
                certificate,
                "{word:?}"
            );
            let client =
                member_client(&authority, id, Some("127.0.0.1:1"), Some(&reference), word).await;
            assert_eq!(client.is_ok(), certificate.is_some(), "{word:?}");
        }
        Ok(())
    }
}
