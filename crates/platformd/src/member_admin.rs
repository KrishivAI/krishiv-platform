// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The way to a member's admin service as the install's statements certificate ([`member_client`]), and the compute
//! routes' side of it ([`InstallMembers`]).

use std::sync::Arc;

use krishiv_platform_computes::backend::{BackendRef, MemberId};
use krishiv_platform_computes::compute_api::{AdminMember, MemberAdmin};
use krishiv_platform_engine_client::AdminClient;
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use serde_json::Value;
use uuid::Uuid;

use crate::compute_specs::{admin_address, program_tls};
use crate::install_authority::InstallAuthority;
use crate::serve::log;

/// A client of the admin service of the member `id`. It connects at its first call.
// The statements certificate until every engine takes the manager's; this caller moves to it first.
pub(crate) async fn member_client(
    authority: &InstallAuthority,
    id: Uuid,
    address: Option<&str>,
    backend_ref: Option<&Value>,
) -> Result<AdminClient, String> {
    let certificate = authority
        .statements_certificate()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("no statements certificate")?;
    let backend_ref = backend_ref
        .and_then(Value::as_object)
        .map(|fields| BackendRef::from_object(fields.clone()));
    let address = admin_address(address, backend_ref.as_ref()).map_err(|e| e.to_string())?;
    let tls = program_tls(&certificate, MemberId(id)).map_err(|e| e.to_string())?;
    AdminClient::connect_lazy(&address, Some(&tls)).map_err(|e| e.to_string())
}

/// [`MemberAdmin`] over the install authority.
#[derive(Debug)]
pub(crate) struct InstallMembers(Arc<InstallAuthority>);

impl InstallMembers {
    /// Over `authority`'s statements certificate.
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
