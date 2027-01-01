// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The handlers of the public sign-in routes mounted so far: `GET /api/v1/auth/setup/{code}`
//! ([`auth::SETUP_LINK`]), `POST /api/v1/auth/setup` ([`auth::SETUP`]) and `POST /api/v1/auth/password`
//! ([`auth::PASSWORD`]); `GET /api/v1/auth/methods` ([`auth::METHODS`]) and `POST
//! /api/v1/auth/oidc/{provider}:begin` ([`auth::OIDC_BEGIN`]) are [`crate::oidc_sign_in`]'s, `GET
//! /api/v1/auth/oidc/{provider}/callback` ([`auth::OIDC_CALLBACK`]) [`crate::oidc_callback`]'s. `GET
//! /api/v1/auth/keys` ([`auth::KEYS`]) answers the `platform` key set to anyone: public keys, and no limit of its own.
//!
//! Each runs as the application role in the open edition's one organization (`tenancy.md` section 4 rule 7: the
//! id `platformd init` wrote to `install_settings`). A redemption or a sign-in writes its audit record in its own
//! transaction, so the session, the record and the change commit together or not at all. A failed sign-in answers
//! one status, code and sentence whatever the reason ([`FAILED_SIGN_IN`]); the reason is the audit record's only.
//! Each handler first counts the request against [`crate::throttle`]'s limits (per peer address; `POST`s also per
//! address tried) and answers `429` with `Retry-After` past one, before it reads the store or a password, and
//! with no audit record.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Extension;
use axum::extract::connect_info::ConnectInfo;
use axum::extract::rejection::PathRejection;
use axum::extract::{FromRef, Path, State};
use axum::http::header::{SET_COOKIE, USER_AGENT};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use krishiv_platform_api::catalog_names::{CatalogNames, WorkspaceMade};
use krishiv_platform_api::member_step::MemberStep;
use krishiv_platform_api::workspace_admin::WorkspaceAdmin;
use krishiv_platform_api::{ApiJson, ApiRouter, Audit, HttpError, MountError, RouteEntry};
use krishiv_platform_store::clock::{Clock, SystemClock};
use krishiv_platform_store::owned::OwnedKind;
use krishiv_platform_store::records::audit::{
    AuditRecord, Object, Outcome as RecordOutcome, Party, PrincipalKind, RecordTable, write_record,
};
use krishiv_platform_store::records::denials::{Denial, Verdict, count_denial};
use krishiv_platform_store::{Store, StoreError, TenantTx};
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{
    ApiError, ErrorCode, FieldProblem, OrgId, PersonId, PlatformId, SupportId,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::auth::{self, KeySet, PasswordSignIn, Setup, SetupLink, SignIn, SignInState};
use crate::authority::AuthorityError;
use crate::compute_token::{ComputeRun, SignerSlot};
use crate::credential::passkey::Party as PasskeyParty;
use crate::credential::password as pw;
use crate::credential::totp::SeedSealer;
use crate::exchange_keys::{ExchangeKeys, NoExchangeKeys};
use crate::oidc_callback;
use crate::oidc_sign_in::{self, NoOidcClient, OidcClient};
use crate::org_mail::OrgMailer;
use crate::session::{self, Origin, Stage};
use crate::setup::{self, Redemption, SetupCompute, SetupError, SetupRequest};
use crate::sign_in::{self, Outcome, SignInError};
use crate::signer::{self, PLATFORM_ISSUER, Signer};
use crate::statement_token::StatementCompute;
use crate::throttle::{DeviceLimits, ExchangeLimits, PickerLimits, SignInLimits, StatementLimits};

/// The sentence of every failed password sign-in (section 2 item 5): an unknown address, a person with no
/// password, a wrong password, and a right one that opens nothing (section 6a rule 1) answer it byte for byte.
pub const FAILED_SIGN_IN: &str = "The address or the password is not right.";

/// The class of `403` when the organization signs in without a password (section 6a rule 3).
pub const PASSWORD_SIGN_IN_OFF: &str = "KRISHIV_PASSWORD_SIGN_IN_OFF";

/// Where the install's signer appears once it is loaded, which is after the listener is up: the local compute loop
/// loads it and puts each rotated key in, and [`crate::mcp_token`] signs with the current one. It is the same slot as
/// the compute tokens'.
pub type McpSigner = SignerSlot;

/// What the handlers need: the store, the host name and version `GET /auth/setup/{code}` shows, the routes'
/// rate limits ([`crate::throttle`]) and the OIDC client ([`crate::oidc_sign_in::OidcClient`]), shared by every
/// clone.
#[derive(Debug, Clone)]
pub struct AuthApi {
    store: Store,
    host: Arc<str>,
    origin: Option<Arc<str>>,
    version: Arc<str>,
    limits: Arc<SignInLimits>,
    device_limits: Arc<DeviceLimits>,
    exchange_limits: Arc<ExchangeLimits>,
    exchange_keys: Arc<dyn ExchangeKeys>,
    statement_limits: Arc<StatementLimits>,
    picker_limits: Arc<PickerLimits>,
    oidc: Arc<dyn OidcClient>,
    clock: Arc<dyn Clock>,
    passkeys: Option<Arc<PasskeyParty>>,
    seed_sealer: Option<Arc<dyn SeedSealer>>,
    mailer: Option<Arc<OrgMailer>>,
    setup_compute: Option<Arc<dyn SetupCompute>>,
    catalog: Option<Arc<dyn CatalogNames>>,
    mcp_signer: McpSigner,
    compute_tokens: Option<(Arc<dyn ComputeRun>, SignerSlot)>,
    statement_tokens: Option<(Arc<dyn StatementCompute>, SignerSlot)>,
    workspace_admin: Option<Arc<dyn WorkspaceAdmin>>,
    member_step: Option<Arc<dyn MemberStep>>,
    owned: Arc<Vec<OwnedKind>>,
}

impl AuthApi {
    /// The handlers' state over `store`; `host` is the install's public host name, with `:<port>` when it is not
    /// served on 443 (without [`Self::with_origin`] the OIDC `redirect_uri` is `https://<host>/...`, which a
    /// provider compares exactly), `version` the serving `platformd`'s. The rate limits are [`crate::throttle`]'s defaults; the OIDC client is [`NoOidcClient`].
    #[must_use]
    pub fn new(store: Store, host: impl Into<Arc<str>>, version: impl Into<Arc<str>>) -> Self {
        Self {
            store,
            host: host.into(),
            origin: None,
            version: version.into(),
            limits: Arc::new(SignInLimits::default()),
            device_limits: Arc::new(DeviceLimits::default()),
            exchange_limits: Arc::new(ExchangeLimits::default()),
            exchange_keys: Arc::new(NoExchangeKeys),
            statement_limits: Arc::new(StatementLimits::default()),
            picker_limits: Arc::new(PickerLimits::default()),
            oidc: Arc::new(NoOidcClient),
            clock: Arc::new(SystemClock),
            passkeys: None,
            seed_sealer: None,
            mailer: None,
            setup_compute: None,
            catalog: None,
            mcp_signer: McpSigner::default(),
            compute_tokens: None,
            statement_tokens: None,
            workspace_admin: None,
            member_step: None,
            owned: Arc::new(Vec::new()),
        }
    }

    /// The same state with the maker of setup's compute `default` ([`SetupCompute`]); without one, setup makes
    /// no compute.
    #[must_use]
    pub fn with_setup_compute(mut self, maker: Arc<dyn SetupCompute>) -> Self {
        self.setup_compute = Some(maker);
        self
    }

    /// The same state with the catalog, which gives the workspace setup makes its default catalogs; without one,
    /// it gets none here.
    #[must_use]
    pub fn with_catalog(mut self, catalog: Arc<dyn CatalogNames>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// The same state with what [`crate::compute_token`]'s route needs: who may run on a compute, and the place the
    /// signer is put in; without them it answers `503`.
    #[must_use]
    pub fn with_compute_tokens(mut self, run: Arc<dyn ComputeRun>, signer: SignerSlot) -> Self {
        self.compute_tokens = Some((run, signer));
        self
    }

    /// The same state with what [`crate::statement_token`]'s route needs: the compute's `RUN` and statement
    /// surface, and the place the signer is put in; without them it answers `503`.
    #[must_use]
    pub fn with_statement_tokens(
        mut self,
        compute: Arc<dyn StatementCompute>,
        signer: SignerSlot,
    ) -> Self {
        self.statement_tokens = Some((compute, signer));
        self
    }

    /// The same state with the decision a change of a workspace's members takes under its own locks
    /// ([`WorkspaceAdmin`]); without one, those changes answer `500` and write nothing.
    #[must_use]
    pub fn with_workspace_admin(mut self, admin: Arc<dyn WorkspaceAdmin>) -> Self {
        self.workspace_admin = Some(admin);
        self
    }

    /// The decision of [`Self::with_workspace_admin`].
    pub(crate) fn workspace_admin(&self) -> Option<&Arc<dyn WorkspaceAdmin>> {
        self.workspace_admin.as_ref()
    }

    /// The same state with what a workspace member gets in the transaction that adds them ([`MemberStep`]); without
    /// one, an add makes the membership alone.
    #[must_use]
    pub fn with_member_step(mut self, step: Arc<dyn MemberStep>) -> Self {
        self.member_step = Some(step);
        self
    }

    /// The step of [`Self::with_member_step`].
    pub(crate) fn member_step(&self) -> Option<&Arc<dyn MemberStep>> {
        self.member_step.as_ref()
    }

    /// The same state with the kinds of object a principal owns, as the modules register them
    /// ([`krishiv_platform_store::owned`]): `GET /org/people/{p}/owned` lists them and `:deactivate`'s
    /// `reassign_to` moves them. Without any the list is empty and a reassign moves nothing.
    #[must_use]
    pub fn with_owned_kinds(mut self, kinds: impl IntoIterator<Item = OwnedKind>) -> Self {
        self.owned = Arc::new(kinds.into_iter().collect());
        self
    }

    /// The same state with the console's origin (`http://` or `https://`, a host and an optional port, as
    /// `platformd` is configured), which the device flow's links and the OIDC `redirect_uri` start with; without
    /// one they are `https://<host>`.
    #[must_use]
    pub fn with_origin(mut self, origin: impl Into<Arc<str>>) -> Self {
        self.origin = Some(origin.into());
        self
    }

    /// The same state with the passkey relying party ([`crate::passkey_routes`]); without one the passkey routes
    /// answer `503`.
    #[must_use]
    pub fn with_passkeys(mut self, party: PasskeyParty) -> Self {
        self.passkeys = Some(Arc::new(party));
        self
    }

    /// The same state with what seals authenticator app seeds; without it the authenticator routes answer `503`.
    #[must_use]
    pub fn with_seed_sealer(mut self, sealer: Arc<dyn SeedSealer>) -> Self {
        self.seed_sealer = Some(sealer);
        self
    }

    /// The same state with what sends the organization's emails; without it the mail server's routes answer `503`
    /// and an invitation is only a link.
    #[must_use]
    pub fn with_mailer(mut self, mailer: OrgMailer) -> Self {
        self.mailer = Some(Arc::new(mailer));
        self
    }

    /// The same state with the holder of the signer of MCP access tokens; while it is empty,
    /// `POST /auth/mcp-token` answers `503`.
    #[must_use]
    pub fn with_mcp_signer(mut self, holder: McpSigner) -> Self {
        self.mcp_signer = holder;
        self
    }

    /// The same state with another OIDC client.
    #[must_use]
    pub fn with_oidc(mut self, client: Arc<dyn OidcClient>) -> Self {
        self.oidc = client;
        self
    }

    /// The same state with other rate limits.
    #[must_use]
    pub fn with_limits(mut self, limits: SignInLimits) -> Self {
        self.limits = Arc::new(limits);
        self
    }

    /// The clock the sign-in denials are counted by ([`SystemClock`] by default; a test pins it).
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// The minute a denial is counted in: the start of this `platformd`'s current minute (`count_denial` takes the
    /// caller's clock, not the database's).
    pub(crate) fn denial_minute(&self) -> Timestamp {
        let now = self.clock.now();
        Timestamp::from_second(now.as_second() - now.as_second().rem_euclid(60)).unwrap_or(now)
    }

    /// The same state with the key sets of the issuers a token exchange trusts
    /// ([`crate::exchange_keys::OutboundExchangeKeys`]); without them only a Kubernetes rule's pasted keys verify.
    #[must_use]
    pub fn with_exchange_keys(mut self, keys: Arc<dyn ExchangeKeys>) -> Self {
        self.exchange_keys = keys;
        self
    }

    /// The same state with another token exchange limit.
    #[must_use]
    pub fn with_exchange_limits(mut self, limits: ExchangeLimits) -> Self {
        self.exchange_limits = Arc::new(limits);
        self
    }

    /// The same state with other device page lookup limits.
    #[must_use]
    pub fn with_device_limits(mut self, limits: DeviceLimits) -> Self {
        self.device_limits = Arc::new(limits);
        self
    }

    /// The same state with other statement token mint limits.
    #[must_use]
    pub fn with_statement_limits(mut self, limits: StatementLimits) -> Self {
        self.statement_limits = Arc::new(limits);
        self
    }

    /// The clock's time.
    pub(crate) fn now(&self) -> Timestamp {
        self.clock.now()
    }

    /// What [`crate::compute_token`]'s route needs, when the install has it.
    pub(crate) fn compute_tokens(&self) -> Option<(&dyn ComputeRun, &SignerSlot)> {
        self.compute_tokens
            .as_ref()
            .map(|(run, signer)| (run.as_ref(), signer))
    }

    /// The same state with another limit of the principal search.
    #[must_use]
    pub fn with_picker_limits(mut self, limits: PickerLimits) -> Self {
        self.picker_limits = Arc::new(limits);
        self
    }

    /// The store the handlers and the authentication layer read.
    pub(crate) fn store(&self) -> &Store {
        &self.store
    }

    /// The console's origin, which its links and the OIDC callback address start with: the configured one (no
    /// trailing `/`), else `https://<host>`.
    pub(crate) fn origin(&self) -> String {
        match &self.origin {
            Some(origin) => origin.trim_end_matches('/').to_owned(),
            None => format!("https://{}", self.host),
        }
    }

    /// The console's device page (RFC 8628 `verification_uri`) at [`Self::origin`].
    pub(crate) fn device_page(&self) -> String {
        format!("{}/device", self.origin())
    }

    /// The console's page where a person allows or denies an MCP client, at [`Self::origin`].
    pub(crate) fn consent_page(&self) -> String {
        format!("{}/authorize", self.origin())
    }

    /// The signer of MCP access tokens, when it is loaded.
    pub(crate) fn mcp_signer(&self) -> Option<Arc<Signer>> {
        self.mcp_signer.get()
    }

    /// The registered owned kinds.
    pub(crate) fn owned_kinds(&self) -> &[OwnedKind] {
        &self.owned
    }

    /// The routes' rate limits.
    pub(crate) fn limits(&self) -> &SignInLimits {
        &self.limits
    }

    /// The device page's lookup limits.
    pub(crate) fn device_limits(&self) -> &DeviceLimits {
        &self.device_limits
    }

    /// The token exchange's limit per service principal.
    pub(crate) fn exchange_limits(&self) -> &ExchangeLimits {
        &self.exchange_limits
    }

    /// The token exchange's issuer keys.
    pub(crate) fn exchange_keys(&self) -> &dyn ExchangeKeys {
        self.exchange_keys.as_ref()
    }

    /// The statement token's mint limits.
    pub(crate) fn statement_limits(&self) -> &StatementLimits {
        &self.statement_limits
    }

    /// What [`crate::statement_token`]'s route needs, when the install has it.
    pub(crate) fn statement_tokens(&self) -> Option<(&dyn StatementCompute, &SignerSlot)> {
        self.statement_tokens
            .as_ref()
            .map(|(compute, signer)| (compute.as_ref(), signer))
    }

    /// The principal search's limit.
    pub(crate) fn picker_limits(&self) -> &PickerLimits {
        &self.picker_limits
    }

    /// The OIDC client.
    pub(crate) fn oidc(&self) -> &dyn OidcClient {
        self.oidc.as_ref()
    }

    /// What seals an authenticator app's seed, when the install has a root key.
    pub(crate) fn seed_sealer(&self) -> Option<&dyn SeedSealer> {
        self.seed_sealer.as_deref()
    }

    /// What sends the organization's emails.
    pub(crate) fn mailer(&self) -> Option<&OrgMailer> {
        self.mailer.as_deref()
    }

    /// The passkey relying party, when the install has one.
    pub(crate) fn passkeys(&self) -> Option<&PasskeyParty> {
        self.passkeys.as_deref()
    }
}

/// The entries [`mount`] mounts, for a route table that holds only these (a test's, or `platformd` until every
/// identity route has its handler); the caller's sessions and tokens are [`crate::own`]'s.
#[must_use]
pub fn entries() -> Vec<&'static RouteEntry> {
    vec![
        &auth::SETUP_LINK,
        &auth::SETUP,
        &auth::PASSWORD,
        &auth::METHODS,
        &auth::KEYS,
        &auth::OIDC_BEGIN,
        &auth::OIDC_CALLBACK,
        &auth::INVITATION,
        &auth::ACCEPT,
        &auth::DEVICE,
        &auth::TOKEN,
        &auth::CLIENTS,
        &auth::AUTHORIZE,
        &auth::MCP_TOKEN,
    ]
}

/// Mounts [`entries`] on a router whose state gives an [`AuthApi`].
///
/// # Errors
/// [`MountError`] as [`ApiRouter::mount`].
pub fn mount<S>(router: ApiRouter<S>) -> Result<ApiRouter<S>, MountError>
where
    S: Clone + Send + Sync + 'static,
    AuthApi: FromRef<S>,
{
    router
        .mount(&auth::SETUP_LINK, setup_link)?
        .mount(&auth::SETUP, setup)?
        .mount(&auth::PASSWORD, password)?
        .mount(&auth::METHODS, oidc_sign_in::methods)?
        .mount(&auth::KEYS, keys)?
        .mount(&auth::OIDC_BEGIN, oidc_sign_in::begin)?
        .mount(&auth::OIDC_CALLBACK, oidc_callback::callback)?
        .mount(&auth::INVITATION, crate::invitation::get)?
        .mount(&auth::ACCEPT, crate::accept::accept)
        .and_then(crate::device_routes::mount_auth)
        .and_then(crate::mcp_routes::mount_auth)
}

/// Where the request came from: the `User-Agent` and the peer's address when the listener gives one.
pub(crate) struct Caller {
    pub(crate) user_agent: Option<String>,
    pub(crate) address: Option<IpAddr>,
}

impl Caller {
    pub(crate) fn of(
        headers: &HeaderMap,
        peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    ) -> Self {
        Self {
            user_agent: headers
                .get(USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned),
            address: peer.map(|Extension(ConnectInfo(a))| a.ip()),
        }
    }
}

/// The audit action of an entry; every route here records one.
pub(crate) fn action(entry: &'static RouteEntry) -> &'static str {
    match entry.audit {
        Audit::Action(action) => action,
        _ => "",
    }
}

/// `GET /api/v1/auth/keys`: the keys of the issuer `platform` that still verify (`next`, `current` and `previous`), by
/// `kid`, and of no other issuer. Read from the database each time, so every `platformd` of an install answers the
/// same set and a new key is in it at once. A row that is no P-256 key fails the read: a set without it would look as
/// if that key had been retired.
async fn keys(State(api): State<AuthApi>) -> Result<ApiJson<KeySet>, HttpError> {
    let rows = api
        .store()
        .verification_keys(PLATFORM_ISSUER)
        .await
        .map_err(|e| store_failure(&e))?;
    let keys = rows
        .iter()
        .map(|(kid, public_key)| signer::jwk(kid, public_key))
        .collect::<Result<Vec<_>, _>>()
        .map_err(not_signed(
            "a `platform` row of signing_keys is no P-256 public key",
        ))?;
    Ok(ApiJson(KeySet { keys }))
}

/// `GET /api/v1/auth/setup/{code}`.
async fn setup_link(
    State(api): State<AuthApi>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    path: Result<Path<String>, PathRejection>,
) -> Result<Response, HttpError> {
    let address = peer.map(|Extension(ConnectInfo(a))| a.ip());
    if let Err(refused) = api.limits.peer(auth::SETUP_LINK.path, address) {
        return Ok(refused.into_response());
    }
    let Path(code) = path.map_err(|_| HttpError(ApiError::not_found()))?;
    match setup::peek(&api.store, &code, &api.host, &api.version).await {
        Ok(Some(link)) => Ok(ApiJson::<SetupLink>(link).into_response()),
        Ok(None) => Err(HttpError(ApiError::not_found())),
        Err(e) => Err(store_failure(&e)),
    }
}

/// `POST /api/v1/auth/setup`: redeems the link, makes setup's compute `default` (for a `setup` link, through the
/// [`SetupCompute`] given), opens the restricted session of the enrolment window (section 6a rule 1) and records
/// `organization.setup`, in one transaction.
async fn setup(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<Setup>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api
        .limits
        .peer(auth::SETUP.path, from.address)
        .and_then(|_| api.limits.address(auth::SETUP.path, &body.email))
    {
        return Ok(refused.into_response());
    }
    let request = SetupRequest {
        code: body.code.expose(),
        organization: body.organization.as_deref(),
        name: &body.name,
        email: &body.email,
        password: body.password.expose(),
    };
    let redeemed = setup::redeem(&api.store, &request)
        .await
        .map_err(setup_refusal)?;
    let mut tx = redeemed.tx;
    if let (Redemption::Setup, Some(workspace_id), Some(catalog)) =
        (redeemed.kind, redeemed.workspace_id, &api.catalog)
    {
        let made = WorkspaceMade {
            org_id: redeemed.org_id,
            workspace_id,
            name: setup::DEFAULT_WORKSPACE,
            owner_id: redeemed.principal_id,
        };
        catalog.made(&mut tx, made).await.map_err(HttpError)?;
    }
    if let (Redemption::Setup, Some(workspace_id), Some(maker)) =
        (redeemed.kind, redeemed.workspace_id, &api.setup_compute)
    {
        maker
            .make(
                &mut tx,
                redeemed.org_id,
                workspace_id,
                redeemed.principal_id,
            )
            .await
            .map_err(HttpError)?;
    }
    let address = from.address.map(|a| a.to_string());
    let origin = Origin {
        client: from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let opened = session::open(
        &mut tx,
        redeemed.org_id,
        redeemed.principal_id,
        Stage::Enrol,
        &origin,
    )
    .await
    .map_err(crate::own::credential_failure)?;

    let person = PersonId::from_uuid(redeemed.principal_id).to_string();
    let org = OrgId::from_uuid(redeemed.org_id).to_string();
    let link = match redeemed.kind {
        Redemption::Setup => "setup",
        Redemption::Recover => "recover",
    };
    let support = support.map(|Extension(s)| s.to_string());
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::SETUP),
        RecordOutcome::Allowed,
    );
    record.principal = Some(Party {
        id: &person,
        name: Some(&redeemed.name),
        kind: PrincipalKind::Person,
    });
    record.object = Some(Object {
        kind: "organization",
        id: Some(&org),
        name: redeemed.organization.as_deref(),
    });
    let details = [("link", link)];
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support.as_deref();
    write_record(&mut tx, &record)
        .await
        .map_err(|e| store_failure(&e))?;
    commit(tx).await?;
    api.limits.succeeded(auth::SETUP.path, &body.email);
    Ok(signed_in(
        SignIn {
            state: SignInState::Enrol,
            second_steps: Vec::new(),
        },
        &session::set_cookie(&opened.text, opened.stage),
    ))
}

/// `POST /api/v1/auth/password`.
async fn password(
    State(api): State<AuthApi>,
    support: Option<Extension<SupportId>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordSignIn>,
) -> Result<Response, HttpError> {
    let from = Caller::of(&headers, peer);
    if let Err(refused) = api
        .limits
        .peer(auth::PASSWORD.path, from.address)
        .and_then(|_| api.limits.address(auth::PASSWORD.path, &body.email))
    {
        return Ok(refused.into_response());
    }
    let Some(identity) = api
        .store
        .install_identity()
        .await
        .map_err(|e| store_failure(&e))?
    else {
        let support = support.map(|Extension(s)| s.to_string());
        return Err(not_set_up(&api, &from, support.as_deref(), &body).await);
    };
    let address = from.address.map(|a| a.to_string());
    let origin = Origin {
        client: from.user_agent.as_deref(),
        address: address.as_deref(),
    };
    let attempt = sign_in::password(
        &api.store,
        identity.org_id,
        &body.email,
        body.password.expose(),
        &origin,
    )
    .await;
    let attempt = match attempt {
        Ok(attempt) => attempt,
        Err(SignInError::NotSetUp) => {
            let support = support.map(|Extension(s)| s.to_string());
            return Err(not_set_up(&api, &from, support.as_deref(), &body).await);
        }
        Err(SignInError::PasswordSignInOff) => {
            let support = support.map(|Extension(s)| s.to_string());
            return Err(password_sign_in_off(
                &api,
                identity.org_id,
                &from,
                support.as_deref(),
                &body,
            )
            .await);
        }
        Err(e) => return Err(sign_in_refusal(e)),
    };
    let mut tx = attempt.tx;
    let support = support.map(|Extension(s)| s.to_string());
    let (principal_id, outcome, reason) = match &attempt.outcome {
        Outcome::SecondStep { principal_id, .. } | Outcome::Enrol { principal_id, .. } => {
            (Some(*principal_id), RecordOutcome::Allowed, None)
        }
        // Section 5.1 rule 3: a failed sign-in stores no principal (the name tried is never stored, and the
        // person whose address it was would read as the one acting).
        Outcome::Failed { failure, .. } => (
            None,
            RecordOutcome::Denied {
                chain: None,
                reason_class: Some(failure.reason()),
            },
            Some(failure.reason()),
        ),
    };
    let person = principal_id.map(|p| PersonId::from_uuid(p).to_string());
    let state = match &attempt.outcome {
        Outcome::SecondStep { .. } => "second_step",
        Outcome::Enrol { .. } => "enrol",
        Outcome::Failed { .. } => "failed",
    };
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        RecordTable::Organization,
        action(&auth::PASSWORD),
        outcome,
    );
    // The person of a sign-in that went on (second step or enrolment); never the address tried (section 5.3).
    record.principal = person.as_deref().map(|id| Party {
        id,
        name: None,
        kind: PrincipalKind::Person,
    });
    let details = [("method", "password"), ("state", state)];
    record.details = &details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support.as_deref();
    // A failure is counted first (section 5.4: the organization, the source address, the address and the name
    // tried); past a cap it is only counted.
    let counted = match (reason, from.address) {
        (Some(_), Some(source_address)) => count_denial(
            &mut tx,
            &Denial::SignIn {
                source_address,
                name_hash: name_hash(&body.email),
            },
            api.denial_minute(),
            record.id,
        )
        .await
        .map_err(|e| store_failure(&e))?,
        _ => Verdict::Write,
    };
    if counted == Verdict::Write {
        write_record(&mut tx, &record)
            .await
            .map_err(|e| store_failure(&e))?;
    }
    commit(tx).await?;
    if reason.is_some() {
        return Err(failed_sign_in());
    }
    api.limits.succeeded(auth::PASSWORD.path, &body.email);
    match attempt.outcome {
        Outcome::SecondStep {
            step, second_steps, ..
        } => Ok(signed_in(
            SignIn {
                state: SignInState::SecondStep,
                second_steps,
            },
            &sign_in::set_step_cookie(&step.text),
        )),
        Outcome::Enrol { session, .. } => Ok(signed_in(
            SignIn {
                state: SignInState::Enrol,
                second_steps: Vec::new(),
            },
            &session::set_cookie(&session.text, session.stage),
        )),
        Outcome::Failed { .. } => Err(failed_sign_in()),
    }
}

pub(crate) async fn commit(tx: TenantTx) -> Result<(), HttpError> {
    tx.commit().await.map_err(|e| store_failure(&e))
}

/// `200` with the sign-in's state and the cookie it hands over.
pub(crate) fn signed_in(body: SignIn, cookie: &str) -> Response {
    let mut response = ApiJson(body).into_response();
    match HeaderValue::from_str(cookie) {
        Ok(value) => {
            response.headers_mut().append(SET_COOKIE, value);
            response
        }
        // A cookie is the opaque form's ASCII and fixed attributes; anything else is ours.
        Err(_) => internal("the session cookie is not a header value").into_response(),
    }
}

/// Section 2 item 5's one answer.
pub(crate) fn failed_sign_in() -> HttpError {
    HttpError(ApiError::new(ErrorCode::Unauthenticated, FAILED_SIGN_IN))
}

pub(crate) fn field(field: &str, problem: impl Into<String>, message: &str) -> HttpError {
    HttpError(ApiError::invalid_fields(
        message,
        vec![FieldProblem {
            field: field.to_owned(),
            problem: problem.into(),
        }],
    ))
}

/// The answer of a redemption that made nothing; the link stays unused.
fn setup_refusal(error: SetupError) -> HttpError {
    match error {
        // One answer for an unknown, used or expired code and an install before `init`: the code is the secret.
        SetupError::LinkInvalid => HttpError(ApiError::not_found()),
        SetupError::OrganizationNameMissing => field(
            "organization",
            "is required by a setup link",
            "A setup link needs the organization's name.",
        ),
        SetupError::OrganizationNameNotExpected => field(
            "organization",
            "is refused by a recover link",
            "A recover link makes no organization, so it takes no organization name.",
        ),
        SetupError::Invalid {
            field: name,
            problem,
        } => field(name, problem, &format!("The {name} is not accepted.")),
        SetupError::Password(problem) => {
            field("password", problem, "The password is not accepted.")
        }
        // D 6: the address is an active person's; the page says to use their own sign-in or a reset.
        SetupError::AddressTaken => HttpError(
            ApiError::new(
                ErrorCode::Conflict,
                "Someone already uses this email address.",
            )
            .with_hint("Sign in with it, or use another address."),
        ),
        SetupError::Conflict(cause) => HttpError(
            ApiError::new(ErrorCode::Conflict, "This setup link cannot be used.")
                .with_hint("Run “krishiv admin init” on the server for a new link.")
                .with_cause(cause),
        ),
        SetupError::Hash(_) => internal("the password did not hash"),
        SetupError::Store(e) => store_failure(&e),
    }
}

/// The SHA-256 of the name tried's `email_key`: the denial counters' key (section 5.4); the name is never kept.
fn name_hash(email: &str) -> [u8; 32] {
    Sha256::digest(krishiv_platform_types::names::email_key(email).as_bytes()).into()
}

/// A failed password sign-in's record: no principal (section 5.1 rule 3), the method and `state = failed`.
fn failed_sign_in_record<'a>(
    table: RecordTable,
    reason: &'a str,
    details: &'a [(&'a str, &'a str)],
    from: &'a Caller,
    support: Option<&'a str>,
) -> AuditRecord<'a> {
    let mut record = AuditRecord::new(
        Uuid::new_v4(),
        table,
        action(&auth::PASSWORD),
        RecordOutcome::Denied {
            chain: None,
            reason_class: Some(reason),
        },
    );
    record.details = details;
    record.client_ip = from.address;
    record.user_agent = from.user_agent.as_deref();
    record.support_id = support;
    record
}

/// No organization yet (before `init`, or before the setup link is redeemed): the same time and the same answer as
/// an unknown address, and a row of `install_audit_records` (section 2 item 5), counted by section 5.4's install
/// chain; the record is committed before the answer, and a record that cannot be written is `unavailable`.
async fn not_set_up(
    api: &AuthApi,
    from: &Caller,
    support: Option<&str>,
    body: &PasswordSignIn,
) -> HttpError {
    if pw::verify_unknown_in_slot(body.password.expose())
        .await
        .is_err()
    {
        return internal("the unknown-address password check failed");
    }
    let details = [("method", "password"), ("state", "failed")];
    // The table is a placeholder: `record_install_sign_in` writes the record to `install_audit_records` whatever
    // table it names (there is no organization to hold it).
    let record = failed_sign_in_record(
        RecordTable::Organization,
        "unknown_address",
        &details,
        from,
        support,
    );
    match api
        .store
        .record_install_sign_in(&record, from.address, &name_hash(&body.email))
        .await
    {
        Ok(_) => failed_sign_in(),
        Err(e) => store_failure(&e),
    }
}

/// `sign_in.methods` refuses a password (`passkey_only`, `oidc_only`): a `session.sign_in` record, `denied` with
/// the class's word, counted by section 5.4 and committed before the `403`.
async fn password_sign_in_off(
    api: &AuthApi,
    org_id: Uuid,
    from: &Caller,
    support: Option<&str>,
    body: &PasswordSignIn,
) -> HttpError {
    let details = [("method", "password"), ("state", "failed")];
    let record = failed_sign_in_record(
        RecordTable::Organization,
        "password_sign_in_off",
        &details,
        from,
        support,
    );
    let written = async {
        let mut tx = api.store.organization(org_id).await?;
        let counted = match from.address {
            Some(source_address) => {
                count_denial(
                    &mut tx,
                    &Denial::SignIn {
                        source_address,
                        name_hash: name_hash(&body.email),
                    },
                    api.denial_minute(),
                    record.id,
                )
                .await?
            }
            None => Verdict::Write,
        };
        if counted == Verdict::Write {
            write_record(&mut tx, &record).await?;
        }
        tx.commit().await
    }
    .await;
    match written {
        Ok(()) => sign_in_refusal(SignInError::PasswordSignInOff),
        Err(e) => store_failure(&e),
    }
}

fn sign_in_refusal(error: SignInError) -> HttpError {
    match error {
        SignInError::NotSetUp => failed_sign_in(),
        SignInError::PasswordSignInOff => HttpError(
            ApiError::new(
                ErrorCode::PermissionDenied,
                "Your organization does not sign in with a password. Use the other way to sign in.",
            )
            .with_class(PASSWORD_SIGN_IN_OFF, None),
        ),
        SignInError::Credential(_) => internal("a credential check failed"),
        SignInError::Store(e) => store_failure(&e),
    }
}

/// A store failure: `unavailable` when the database cannot be reached, or ended the transaction on a deadlock
/// (`40P01`) or a serialization failure (`40001`), which two crossing changes can meet and a retry gets past (both
/// retry); `internal` otherwise.
pub(crate) fn store_failure(error: &StoreError) -> HttpError {
    let unreachable = matches!(
        error,
        StoreError::Database(
            sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) | sqlx::Error::PoolClosed
        )
    );
    let crossed = match error {
        StoreError::Database(sqlx::Error::Database(d)) => {
            matches!(d.code().as_deref(), Some("40P01" | "40001"))
        }
        _ => false,
    };
    if unreachable {
        HttpError(
            ApiError::new(
                ErrorCode::Unavailable,
                "Krishiv is not available right now. Try again in a minute.",
            )
            .with_cause(krishiv_platform_api::store_cause(error)),
        )
    } else if crossed {
        HttpError(
            ApiError::new(
                ErrorCode::Unavailable,
                "Another change to the same people or objects ran at the same time.",
            )
            .with_hint("Retry the request.")
            .with_cause(krishiv_platform_api::store_cause(error)),
        )
    } else {
        internal(krishiv_platform_api::store_cause(error))
    }
}

/// [`internal`] for a value that is not the JSON it must be: `what`, and the serializer's cause after it.
pub(crate) fn bad_json(what: &'static str) -> impl Fn(serde_json::Error) -> HttpError {
    move |e| {
        internal(
            Cause::new(what)
                .words(": ")
                .cause(&krishiv_platform_api::json_cause(&e)),
        )
    }
}

/// [`internal`] for a key or a token that could not be made: `what`, and the authority's cause after it.
pub(crate) fn not_signed(what: &'static str) -> impl Fn(AuthorityError) -> HttpError {
    move |e| internal(Cause::new(what).words(": ").cause(&e.cause()))
}

pub(crate) fn internal(cause: impl Into<Cause>) -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "This did not finish. Try again. If it keeps happening, send the support id to your admin.").with_cause(cause),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_database_that_cannot_be_reached_is_unavailable() {
        for error in [
            sqlx::Error::PoolTimedOut,
            sqlx::Error::PoolClosed,
            sqlx::Error::Io(std::io::ErrorKind::ConnectionRefused.into()),
        ] {
            let error = store_failure(&StoreError::Database(error)).0;
            assert_eq!(error.code(), ErrorCode::Unavailable);
            assert_eq!(
                error.message(),
                "Krishiv is not available right now. Try again in a minute."
            );
            assert!(error.cause().is_some());
        }
    }
}
