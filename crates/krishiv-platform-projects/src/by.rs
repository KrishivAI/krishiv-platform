// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Who makes a request and with what, as every record of this crate names them.

use krishiv_platform_api::{Caller, CallerToken, store_error};
use krishiv_platform_store::records::audit::{AuditRecord, Party, PrincipalKind};
use krishiv_platform_store::{StoreError, TenantTx};
use krishiv_platform_types::{ApiError, PersonId, PlatformId, ServicePrincipalId, SupportId};

/// Who asks, and with what.
#[derive(Debug, Clone, Copy)]
pub struct By {
    /// The caller.
    pub caller: Caller,
    /// The token of the request, if it came with one.
    pub token: Option<CallerToken>,
    /// The request's support id.
    pub support: Option<SupportId>,
}

/// What a record says of a [`By`]; it outlives the records that borrow it.
pub(crate) struct Signature {
    principal: String,
    kind: PrincipalKind,
    token: Option<String>,
    support: Option<String>,
}

impl By {
    /// The caller's kind, read from its row, with the ids as records name them.
    pub(crate) async fn signature(&self, tx: &mut TenantTx) -> Result<Signature, ApiError> {
        let id = self.caller.principal_id;
        let kind: String = sqlx::query_scalar("SELECT kind FROM principals WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(|e| store_error(StoreError::from(e)))?;
        let (kind, principal) = match kind.as_str() {
            "person" => (PrincipalKind::Person, PersonId::from_uuid(id).to_string()),
            "agent" => (
                PrincipalKind::Agent,
                ServicePrincipalId::from_uuid(id).to_string(),
            ),
            _ => (
                PrincipalKind::Service,
                ServicePrincipalId::from_uuid(id).to_string(),
            ),
        };
        Ok(Signature {
            principal,
            kind,
            token: self.token.map(|token| token.0.to_string()),
            support: self.support.map(|support| support.to_string()),
        })
    }
}

impl Signature {
    /// Names the principal, the token and the support id on `record`.
    pub(crate) fn sign<'a>(&'a self, record: &mut AuditRecord<'a>) {
        record.principal = Some(Party {
            id: &self.principal,
            name: None,
            kind: self.kind,
        });
        record.token_id = self.token.as_deref();
        record.support_id = self.support.as_deref();
    }
}
