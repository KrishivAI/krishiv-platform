// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The test sign-in method: its provider posts a form with the reference and the person's address, unsigned.

use krishiv_platform_identity::sign_in_method::{
    Answer, BeginRequest, FinishRequest, MethodError, MethodFuture, ProvenIdentity, SignInMethod,
};

/// The method's name.
pub(crate) const METHOD: &str = "test";
/// Where its provider is.
pub(crate) const PROVIDER: &str = "https://idp.example.com/sso?reference=";

#[derive(Debug)]
pub(crate) struct Posted;

impl SignInMethod for Posted {
    fn name(&self) -> &'static str {
        METHOD
    }

    fn answer(&self) -> Answer {
        Answer::Form
    }

    fn begin<'a>(&'a self, request: &'a BeginRequest<'a>) -> MethodFuture<'a, String> {
        Box::pin(async move { Ok(format!("{PROVIDER}{}", request.reference)) })
    }

    fn finish<'a>(&'a self, request: &'a FinishRequest<'a>) -> MethodFuture<'a, ProvenIdentity> {
        Box::pin(async move {
            let field = |name| {
                let value = request.field(name).map(str::to_owned);
                value.ok_or(MethodError::Refused("a field is missing"))
            };
            Ok(ProvenIdentity {
                subject: field("email")?,
                email: Some(field("email")?),
                email_verified: Some(true),
                reference: field("reference")?,
            })
        })
    }
}
