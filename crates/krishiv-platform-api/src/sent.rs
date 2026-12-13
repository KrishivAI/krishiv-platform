// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! What a request was sent with, as its audit records name it: the support id
//! and the bearer token. One extractor for both, so a route that records the one records the other.

use std::convert::Infallible;

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use krishiv_platform_store::records::audit::AuditRecord;
use krishiv_platform_types::SupportId;

use crate::CallerToken;

/// The request's support id and the id of its bearer token, in the form records hold them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sent {
    support: Option<String>,
    token: Option<String>,
}

impl Sent {
    /// Puts both on `record`. A console session has no token.
    pub fn stamp<'a>(&'a self, record: &mut AuditRecord<'a>) {
        record.support_id = self.support.as_deref();
        record.token_id = self.token.as_deref();
    }
}

impl<S: Sync> FromRequestParts<S> for Sent {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let sent = &parts.extensions;
        Ok(Self {
            support: sent.get::<SupportId>().map(ToString::to_string),
            token: sent.get::<CallerToken>().map(|t| t.0.to_string()),
        })
    }
}
