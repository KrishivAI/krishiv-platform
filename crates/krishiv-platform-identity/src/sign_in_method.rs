// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A sign-in method that a build of the platform adds beside OpenID Connect: [`SignInMethod`]. The method knows its
//! provider's protocol: where the browser goes, and whom the provider's answer names. The platform does the rest in
//! [`crate::method_sign_in`]: the routes, the browser's cookie, the bind to a person, the session and the records.
//!
//! **What the platform checks before [`SignInMethod::finish`]:** the browser is the one that began, within 10 minutes,
//! with this provider of this organization, and the provider is enabled. **After it:** the answer belongs to this
//! sign-in ([`ProvenIdentity::reference`]).
//!
//! **What the method must check:** the answer is genuine, from [`SignInProvider::issuer`], meant for this install
//! ([`FinishRequest::callback`]), in time and not used before. For the last it keeps its own record of used answers,
//! and writes it before it names the person: the platform does not know what makes two answers the same.

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use krishiv_platform_store::Store;
use uuid::Uuid;

use crate::sign_in_provider::SignInProvider;

/// What a call of a method answers.
pub type MethodFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, MethodError>> + Send + 'a>>;

/// A sign-in method. A build names its methods to [`crate::routes::AuthApi::with_sign_in_methods`] and to
/// [`Store::with_sign_in_methods`].
pub trait SignInMethod: Send + Sync + fmt::Debug {
    /// The method's name in `sign_in_providers.method`, in records and in the API: one that
    /// [`krishiv_platform_store::ways_in::valid_method`] takes. It never changes, since people are bound under it.
    fn name(&self) -> &'static str;

    /// How the provider sends its answer.
    fn answer(&self) -> Answer;

    /// The `https` address the browser goes to, with [`BeginRequest::reference`] in it in the form the protocol has for
    /// it. No transaction is open.
    fn begin<'a>(&'a self, request: &'a BeginRequest<'a>) -> MethodFuture<'a, String>;

    /// Checks the provider's answer (the module doc) and says whom it names. No transaction is open.
    fn finish<'a>(&'a self, request: &'a FinishRequest<'a>) -> MethodFuture<'a, ProvenIdentity>;
}

/// How a provider sends its answer to the callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// A redirect: `GET` with the answer in the query.
    Query,
    /// A form the provider's page posts from its own site.
    Form,
}

/// The start of a sign-in.
///
/// `Debug` leaves out the reference and the verifier: they are credentials.
pub struct BeginRequest<'a> {
    /// The install's store.
    pub store: &'a Store,
    /// The organization.
    pub org_id: Uuid,
    /// The provider, enabled.
    pub provider: &'a SignInProvider,
    /// The address the provider answers to.
    pub callback: &'a str,
    /// This sign-in's reference: a letter and 32 hexadecimal digits, so it can be an XML id. The provider's answer must
    /// carry it, under the provider's signature.
    pub reference: &'a str,
    /// A secret of this sign-in that only the browser and the platform have, for a method that proves to the provider
    /// that both halves are one: 43 characters of base64url, as an RFC 7636 `code_verifier`.
    pub verifier: &'a str,
}

impl fmt::Debug for BeginRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BeginRequest")
            .field("org_id", &self.org_id)
            .field("provider", &self.provider.id)
            .finish_non_exhaustive()
    }
}

/// The provider's answer.
///
/// `Debug` leaves out the answer and the verifier: they are credentials.
pub struct FinishRequest<'a> {
    /// The install's store.
    pub store: &'a Store,
    /// The organization.
    pub org_id: Uuid,
    /// The provider, enabled.
    pub provider: &'a SignInProvider,
    /// The address the provider answered to.
    pub callback: &'a str,
    /// The answer's fields as sent, decoded, in their order; a field sent twice is here twice.
    pub fields: &'a [(String, String)],
    /// [`BeginRequest::verifier`].
    pub verifier: &'a str,
}

impl fmt::Debug for FinishRequest<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FinishRequest")
            .field("org_id", &self.org_id)
            .field("provider", &self.provider.id)
            .finish_non_exhaustive()
    }
}

impl FinishRequest<'_> {
    /// The value of the field `name`; `None` when it is absent or sent more than once.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&str> {
        let mut found = self.fields.iter().filter(|(field, _)| field == name);
        let (_, value) = found.next()?;
        found.next().is_none().then_some(value.as_str())
    }
}

/// Whom a checked answer names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvenIdentity {
    /// The provider's lasting id of the person: 1 to [`MAX_SUBJECT_BYTES`] bytes without control characters.
    pub subject: String,
    /// Their address, when the answer has one.
    pub email: Option<String>,
    /// Whether the provider verified the address; `None` when it does not say.
    pub email_verified: Option<bool>,
    /// The reference the answer carries, read from what the provider signed.
    pub reference: String,
}

/// The longest [`ProvenIdentity::subject`], in bytes.
pub const MAX_SUBJECT_BYTES: usize = 512;

/// Why a method gave nothing. The text is written to the log and never sent; it is fixed, so that no part of a
/// provider's answer gets there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MethodError {
    /// The provider did not answer.
    #[error("the provider cannot be reached: {0}")]
    Unreachable(&'static str),
    /// The provider says that it signed nobody in: the person declined, or it refused them.
    #[error("the provider signed nobody in")]
    Declined,
    /// The answer was used before.
    #[error("the provider's answer was used before")]
    Used,
    /// The answer, or the provider's settings, do not pass the method's checks.
    #[error("the provider's answer is refused: {0}")]
    Refused(&'static str),
    /// This side failed, such as a database error.
    #[error("the sign-in method failed: {0}")]
    Failed(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sign_in_provider::SignInProvider;
    use krishiv_platform_types::{PlatformId as _, SignInProviderId};

    fn provider() -> SignInProvider {
        SignInProvider {
            id: SignInProviderId::from_uuid(Uuid::nil()),
            method: "test".to_owned(),
            issuer: "urn:test".to_owned(),
            name: "Test".to_owned(),
            owns_email_domains: false,
            enabled: true,
            version: 1,
        }
    }

    #[tokio::test]
    async fn a_field_sent_twice_has_no_value_and_no_credential_is_printed() {
        let provider = provider();
        let options = sqlx::postgres::PgConnectOptions::new();
        let store = Store::connect_lazy(&krishiv_platform_store::StoreConfig {
            app: options.clone(),
            cross_org: options.clone(),
            position: options.clone(),
            housekeeping: options,
            app_max_connections: 1,
            cross_org_max_connections: 1,
            acquire_timeout: std::time::Duration::from_secs(1),
        });
        let fields =
            [("one", "secret-1"), ("two", "a"), ("two", "b")].map(|(k, v)| (k.into(), v.into()));
        let request = FinishRequest {
            store: &store,
            org_id: Uuid::nil(),
            provider: &provider,
            callback: "https://krishiv.test/callback",
            fields: &fields,
            verifier: "secret-2",
        };
        assert_eq!(request.field("one"), Some("secret-1"));
        assert_eq!(request.field("two"), None);
        assert_eq!(request.field("three"), None);
        assert!(!format!("{request:?}").contains("secret"));
        let request = BeginRequest {
            store: &store,
            org_id: Uuid::nil(),
            provider: &provider,
            callback: "https://krishiv.test/callback",
            reference: "secret-3",
            verifier: "secret-4",
        };
        assert!(!format!("{request:?}").contains("secret"));
    }
}
