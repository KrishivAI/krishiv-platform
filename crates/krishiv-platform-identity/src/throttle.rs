// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The rate limits of the public sign-in routes (per address tried and per peer address; test row "rate
//! limits").
//!
//! Two limits, each a sliding window per route:
//! - **per peer address**: every request a route takes from one address (an IPv6 peer is counted by its `/64`,
//!   which one host usually holds whole). A request with no peer address (a listener that gives none) is not
//!   counted here: `platformd serve` serves the public listener with the peer's address. **Behind a reverse proxy
//!   the peer is the proxy**, so the whole organization shares one count (its 51st request in the window is `429`
//!   for everyone, and 50 requests from anyone keep everyone out), unless the forwarded-address rule is set
//!   (`krishiv_platform_api::forwarded`, off by default; `docs/reference/reverse-proxy.md`).
//! - **per address tried**: every try at one e-mail address (its `email_key`, D 6), whether a person has it or
//!   not, so the refusal tells nothing about who exists. A try is counted before the password is checked, so
//!   tries sent at once cannot all pass the check before the first fails; a successful sign-in clears the
//!   address's count. Anyone can spend a person's tries and keep them from signing in with a password for the
//!   window: the price of the limit, accepted (a passkey sign-in is the way round it once it is built).
//!
//! The device page ([`DeviceLimits`]) and the search of principals ([`PickerLimits`]) have limits of their own here.
//!
//! The counts are this process's, in memory: a restart forgets them, and `n` `platformd` processes behind one
//! address allow `n` times the limit (the open edition runs one). At most [`MAX_KEYS`] keys a limit are kept; a
//! full table first drops the keys with no try left in the window, then the one whose newest try is the oldest.
//! **What a full table gives away:** a sender with many peers can push the address under attack out of the
//! per-address table: [`MAX_KEYS`] tries at other addresses (1,311 peers at 50 each; one IPv6 `/48` holds 65,536
//! `/64`s) reset its count, so its 10 tries per window become 10 tries per about 65,546 requests. Refusing new
//! keys instead would let that sender lock every new address out, which is worse, so the oldest key goes. Making
//! room scans the table (linear in [`MAX_KEYS`]) under the limit's one mutex, on the async worker that asked.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::http::HeaderValue;
use axum::http::header::RETRY_AFTER;
use axum::response::{IntoResponse, Response};
use krishiv_platform_api::HttpError;
use krishiv_platform_types::{ApiError, ErrorCode};
use sha2::{Digest, Sha256};

/// The most keys one limit keeps (at most about 1 KB each at the default tries: one `Instant` a try).
pub const MAX_KEYS: usize = 65_536;

/// How many tries a window allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    /// Tries allowed in the window; the next one is refused.
    pub tries: u32,
    /// The window.
    pub window: Duration,
}

/// The default per peer address: 50 requests a route in 10 minutes *(mine)*.
pub const PER_PEER: Limit = Limit {
    tries: 50,
    window: Duration::from_secs(600),
};

/// The default per address tried: 10 tries in 10 minutes *(mine)*.
pub const PER_ADDRESS: Limit = Limit {
    tries: 10,
    window: Duration::from_secs(600),
};

/// Which limit refused a request: `details.reason` of the `429` (PL5's reason).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Too many requests from one peer address.
    PeerAddress,
    /// Too many tries at one e-mail address.
    AddressTried,
    /// Too many failed device code lookups by one principal.
    Principal,
    /// Too many failed device code lookups from one peer address (its wire value is `peer_address`, as
    /// [`Self::PeerAddress`]'s; only the sentence differs).
    DevicePeerAddress,
    /// Too many tokens exchanged for one service principal (its wire value is `principal`, as
    /// [`Self::Principal`]'s; only the sentence differs).
    Exchanged,
    /// Too many statement tokens for one compute by one principal (`compute`).
    StatementCompute,
    /// Too many statement tokens by one principal, all computes together (its wire value is `principal`, as
    /// [`Self::Principal`]'s; only the sentence differs).
    StatementPrincipal,
    /// Too many searches of principals by one principal (its wire value is `principal`, as [`Self::Principal`]'s;
    /// only the sentence differs).
    PickerPrincipal,
}

impl Reason {
    /// The wire value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PeerAddress | Self::DevicePeerAddress => "peer_address",
            Self::AddressTried => "address_tried",
            Self::Principal
            | Self::Exchanged
            | Self::StatementPrincipal
            | Self::PickerPrincipal => "principal",
            Self::StatementCompute => "compute",
        }
    }
}

/// A refused request: which limit, and how long until its oldest try leaves the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("rate limited ({}), retry after {retry_after:?}", reason.as_str())]
pub struct Refused {
    /// The limit.
    pub reason: Reason,
    /// The wait.
    pub retry_after: Duration,
}

impl Refused {
    /// The wait in whole seconds, rounded up, at least 1 (`Retry-After`).
    #[must_use]
    pub fn retry_after_seconds(&self) -> u64 {
        let whole = self.retry_after.as_secs();
        let seconds = if self.retry_after.subsec_nanos() > 0 {
            whole.saturating_add(1)
        } else {
            whole
        };
        seconds.max(1)
    }

    /// The sentence of the `429`: on the device page, how long to wait and that the code is typed again (ux-1
    /// A18: the page's Try again would hit the same limit).
    fn message(&self) -> String {
        match self.reason {
            Reason::Principal | Reason::DevicePeerAddress => {
                let minutes = self.retry_after_seconds().div_ceil(60);
                let unit = if minutes == 1 { "minute" } else { "minutes" };
                format!(
                    "Too many codes that did not match. Wait {minutes} {unit}, then type the code from your \
                     terminal again."
                )
            }
            Reason::PeerAddress | Reason::AddressTried => {
                let minutes = self.retry_after_seconds().div_ceil(60);
                let unit = if minutes == 1 { "minute" } else { "minutes" };
                format!("Too many sign-in tries. Try again in {minutes} {unit}.")
            }
            Reason::Exchanged => {
                let minutes = self.retry_after_seconds().div_ceil(60);
                let unit = if minutes == 1 { "minute" } else { "minutes" };
                format!(
                    "Too many tokens exchanged for this service principal. Try again in {minutes} {unit}."
                )
            }
            Reason::StatementCompute | Reason::StatementPrincipal => {
                let seconds = self.retry_after_seconds();
                let unit = if seconds == 1 { "second" } else { "seconds" };
                format!("Too many statement tokens. Wait {seconds} {unit}, then try again.")
            }
            Reason::PickerPrincipal => "Too many searches. Wait, then try again.".to_owned(),
        }
    }
}

impl IntoResponse for Refused {
    fn into_response(self) -> Response {
        let mut facts = serde_json::Map::new();
        facts.insert(
            "reason".to_owned(),
            serde_json::Value::from(self.reason.as_str()),
        );
        let error = ApiError::new(ErrorCode::RateLimited, self.message()).with_facts(facts);
        let mut response = HttpError(error).into_response();
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from(self.retry_after_seconds()));
        response
    }
}

/// A peer's key: an IPv4 address, or an IPv6 peer's `/64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Peer {
    V4(u32),
    V6(u64),
}

impl Peer {
    fn of(address: IpAddr) -> Self {
        match address {
            IpAddr::V4(v4) => Self::V4(u32::from(v4)),
            IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
                Some(v4) => Self::V4(u32::from(v4)),
                None => {
                    let bits = u128::from(v6);
                    let prefix = bits >> 64;
                    // The top 64 bits of a 128-bit value always fit.
                    Self::V6(u64::try_from(prefix).unwrap_or(u64::MAX))
                }
            },
        }
    }
}

/// The tries of one key in the window, oldest first.
#[derive(Debug, Default)]
struct Tries(VecDeque<Instant>);

/// One limit's keys.
#[derive(Debug)]
struct Table<K> {
    limit: Limit,
    keys: HashMap<K, Tries>,
}

impl<K: Eq + Hash + Copy> Table<K> {
    fn new(limit: Limit) -> Self {
        Self {
            limit,
            keys: HashMap::new(),
        }
    }

    /// Counts a try of `key` at `now`, or answers the wait when the window is full (the refused try is not
    /// counted, so a caller who waits as told is let in).
    fn take(&mut self, key: K, now: Instant) -> Result<(), Duration> {
        let window = self.limit.window;
        if !self.keys.contains_key(&key) && self.keys.len() >= MAX_KEYS {
            self.make_room(now);
        }
        let tries = self.keys.entry(key).or_default();
        while tries
            .0
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= window)
        {
            tries.0.pop_front();
        }
        let allowed = usize::try_from(self.limit.tries).unwrap_or(usize::MAX);
        if tries.0.len() >= allowed {
            let oldest = tries.0.front().copied().unwrap_or(now);
            let wait = window.saturating_sub(now.saturating_duration_since(oldest));
            return Err(wait);
        }
        tries.0.push_back(now);
        Ok(())
    }

    fn clear(&mut self, key: &K) {
        self.keys.remove(key);
    }

    /// Takes back the newest try of `key`: a counted try that turned out not to count.
    fn refund(&mut self, key: &K) {
        if let Some(tries) = self.keys.get_mut(key) {
            tries.0.pop_back();
        }
    }

    /// Takes back the try of `key` counted at `at`, and no other: a later caller's try stays counted. Tries counted
    /// at the same instant are interchangeable, so the newest of them goes.
    fn refund_at(&mut self, key: &K, at: Instant) {
        if let Some(tries) = self.keys.get_mut(key)
            && let Some(index) = tries.0.iter().rposition(|t| *t == at)
        {
            tries.0.remove(index);
        }
    }

    /// Drops every key with no try left in the window; if none, the key whose newest try is the oldest.
    fn make_room(&mut self, now: Instant) {
        let window = self.limit.window;
        self.keys.retain(|_, tries| {
            tries
                .0
                .back()
                .is_some_and(|t| now.saturating_duration_since(*t) < window)
        });
        if self.keys.len() < MAX_KEYS {
            return;
        }
        let stalest = self
            .keys
            .iter()
            .min_by_key(|(_, tries)| tries.0.back().copied())
            .map(|(k, _)| *k);
        if let Some(key) = stalest {
            self.keys.remove(&key);
        }
    }
}

/// The address tried, as a key: the SHA-256 of its `email_key`, so a long body costs no more memory than a short
/// one.
type AddressKey = [u8; 32];

/// One request counted by [`SignInLimits::peer`]: its key and when it was counted, or nothing when the listener gave
/// no address.
#[derive(Debug, PartialEq, Eq)]
pub struct PeerTry(Option<((&'static str, Peer), Instant)>);

/// The sign-in routes' limits; one per `AuthApi`, shared by its clones.
#[derive(Debug)]
pub struct SignInLimits {
    peers: Mutex<Table<(&'static str, Peer)>>,
    addresses: Mutex<Table<(&'static str, AddressKey)>>,
}

impl Default for SignInLimits {
    fn default() -> Self {
        Self::new(PER_PEER, PER_ADDRESS)
    }
}

impl SignInLimits {
    /// Limits of `per_peer` requests a route from one peer address and `per_address` tries at one address.
    #[must_use]
    pub fn new(per_peer: Limit, per_address: Limit) -> Self {
        Self {
            peers: Mutex::new(Table::new(per_peer)),
            addresses: Mutex::new(Table::new(per_address)),
        }
    }

    /// Counts a request of `route` from `peer` (nothing when the listener gave no address). The answer is the try
    /// counted, for [`SignInLimits::peer_refund`]; a caller that takes none back drops it.
    ///
    /// # Errors
    /// [`Refused`] when the peer has used the route's window.
    pub fn peer(&self, route: &'static str, peer: Option<IpAddr>) -> Result<PeerTry, Refused> {
        self.peer_at(route, peer, Instant::now())
    }

    /// Counts a try of `route` at the e-mail address `email`.
    ///
    /// # Errors
    /// [`Refused`] when the address has used the route's window.
    pub fn address(&self, route: &'static str, email: &str) -> Result<(), Refused> {
        self.address_at(route, email, Instant::now())
    }

    /// A successful sign-in at `email`: its tries are forgotten.
    pub fn succeeded(&self, route: &'static str, email: &str) {
        let key = (route, address_key(email));
        self.addresses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear(&key);
    }

    /// The request counted as `counted` is taken back, and no other request's of the same address (a device poll that
    /// found its request: the request's own interval bounds those, section 6).
    pub fn peer_refund(&self, counted: PeerTry) {
        if let Some((key, at)) = counted.0 {
            self.peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refund_at(&key, at);
        }
    }

    pub(crate) fn peer_at(
        &self,
        route: &'static str,
        peer: Option<IpAddr>,
        now: Instant,
    ) -> Result<PeerTry, Refused> {
        let Some(address) = peer else {
            return Ok(PeerTry(None));
        };
        let key = (route, Peer::of(address));
        self.peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(key, now)
            .map(|()| PeerTry(Some((key, now))))
            .map_err(|retry_after| Refused {
                reason: Reason::PeerAddress,
                retry_after,
            })
    }

    pub(crate) fn address_at(
        &self,
        route: &'static str,
        email: &str,
        now: Instant,
    ) -> Result<(), Refused> {
        self.addresses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take((route, address_key(email)), now)
            .map_err(|retry_after| Refused {
                reason: Reason::AddressTried,
                retry_after,
            })
    }
}

/// The default per principal on the device page: 5 failed lookups in 10 minutes (section 6a, RFC 8628 section
/// 5.1; mine).
pub const DEVICE_PER_PRINCIPAL: Limit = Limit {
    tries: 5,
    window: Duration::from_secs(600),
};

/// The default per peer address on the device page: 20 failed lookups in 10 minutes (section 6a; mine).
pub const DEVICE_PER_PEER: Limit = Limit {
    tries: 20,
    window: Duration::from_secs(600),
};

/// The device page's lookup limits (`GET`, `:approve`, `:deny` of `/me/device-requests/{user_code}`, section 6a):
/// failed lookups per principal and per peer address. A lookup is counted *before* the code is looked up, so
/// lookups sent at once cannot all pass the check before the first fails; one that finds its request is taken back
/// ([`DeviceLimits::found`]), so only failed lookups count. In memory, per process, as [`SignInLimits`].
#[derive(Debug)]
pub struct DeviceLimits {
    principals: Mutex<Table<uuid::Uuid>>,
    peers: Mutex<Table<Peer>>,
}

impl Default for DeviceLimits {
    fn default() -> Self {
        Self::new(DEVICE_PER_PRINCIPAL, DEVICE_PER_PEER)
    }
}

impl DeviceLimits {
    /// Limits of `per_principal` and `per_peer` failed lookups.
    #[must_use]
    pub fn new(per_principal: Limit, per_peer: Limit) -> Self {
        Self {
            principals: Mutex::new(Table::new(per_principal)),
            peers: Mutex::new(Table::new(per_peer)),
        }
    }

    /// Counts a lookup by `principal` from `peer` (no peer count when the listener gave no address).
    ///
    /// # Errors
    /// [`Refused`] ([`Reason::Principal`] or [`Reason::DevicePeerAddress`]) when either window is full; nothing is
    /// counted then.
    pub fn lookup(&self, principal: uuid::Uuid, peer: Option<IpAddr>) -> Result<(), Refused> {
        self.lookup_at(principal, peer, Instant::now())
    }

    pub(crate) fn lookup_at(
        &self,
        principal: uuid::Uuid,
        peer: Option<IpAddr>,
        now: Instant,
    ) -> Result<(), Refused> {
        let mut principals = self
            .principals
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        principals
            .take(principal, now)
            .map_err(|retry_after| Refused {
                reason: Reason::Principal,
                retry_after,
            })?;
        if let Some(address) = peer {
            let taken = self
                .peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(Peer::of(address), now);
            if let Err(retry_after) = taken {
                principals.refund(&principal);
                return Err(Refused {
                    reason: Reason::DevicePeerAddress,
                    retry_after,
                });
            }
        }
        Ok(())
    }

    /// The lookup counted by [`DeviceLimits::lookup`] found its request: it is taken back.
    pub fn found(&self, principal: uuid::Uuid, peer: Option<IpAddr>) {
        self.principals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .refund(&principal);
        if let Some(address) = peer {
            self.peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refund(&Peer::of(address));
        }
    }
}

/// The default per peer address on the statement token exchange: 50 unverified assertions in 10 minutes (the
/// act-as design, "The two new routes"; mine).
pub const ACT_AS_PER_PEER: Limit = PER_PEER;

/// The default per member on the statement token exchange: 1,200 verified assertions a minute, above any statement
/// rate a compute admits (mine).
pub const ACT_AS_PER_MEMBER: Limit = Limit {
    tries: 1_200,
    window: Duration::from_secs(60),
};

/// Which limit of the statement token exchange refused a request (the `reason` label of
/// `krishiv_platform_statement_exchanges_limited_total`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActAsLimit {
    /// Too many unverified assertions from one peer address.
    PeerAddress,
    /// Too many verified assertions of one member.
    Member,
}

impl ActAsLimit {
    /// The label value.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PeerAddress => "peer_address",
            Self::Member => "member",
        }
    }
}

/// The statement token exchange's limits: unverified assertions per peer address, counted *before* the assertion is
/// verified and taken back when it verifies ([`ActAsLimits::verified`]), so a peer is limited before any work
/// and only by what it cannot prove; verified assertions per member. In memory, per process, as [`SignInLimits`].
#[derive(Debug)]
pub struct ActAsLimits {
    peers: Mutex<Table<Peer>>,
    members: Mutex<Table<uuid::Uuid>>,
}

impl Default for ActAsLimits {
    fn default() -> Self {
        Self::new(ACT_AS_PER_PEER, ACT_AS_PER_MEMBER)
    }
}

impl ActAsLimits {
    /// Limits of `per_peer` unverified and `per_member` verified assertions.
    #[must_use]
    pub fn new(per_peer: Limit, per_member: Limit) -> Self {
        Self {
            peers: Mutex::new(Table::new(per_peer)),
            members: Mutex::new(Table::new(per_member)),
        }
    }

    /// Counts a request from `peer` before its assertion is verified (nothing when the listener gave no address).
    ///
    /// # Errors
    /// [`ActAsLimit::PeerAddress`] when the peer's window is full.
    pub fn peer(&self, peer: Option<IpAddr>) -> Result<(), ActAsLimit> {
        self.peer_at(peer, Instant::now())
    }

    /// The request's assertion verified for `member`: the peer's try is taken back and the member's counted.
    ///
    /// # Errors
    /// [`ActAsLimit::Member`] when the member's window is full.
    pub fn verified(&self, peer: Option<IpAddr>, member: uuid::Uuid) -> Result<(), ActAsLimit> {
        self.verified_at(peer, member, Instant::now())
    }

    pub(crate) fn peer_at(&self, peer: Option<IpAddr>, now: Instant) -> Result<(), ActAsLimit> {
        let Some(address) = peer else {
            return Ok(());
        };
        self.peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(Peer::of(address), now)
            .map_err(|_| ActAsLimit::PeerAddress)
    }

    pub(crate) fn verified_at(
        &self,
        peer: Option<IpAddr>,
        member: uuid::Uuid,
        now: Instant,
    ) -> Result<(), ActAsLimit> {
        if let Some(address) = peer {
            self.peers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refund(&Peer::of(address));
        }
        self.members
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(member, now)
            .map_err(|_| ActAsLimit::Member)
    }
}

/// The default per service principal of the token exchange: 300 accepted exchanges in 10 minutes
/// (`platform-id2-token-exchange.md` section 8; mine).
pub const EXCHANGE_PER_PRINCIPAL: Limit = Limit {
    tries: 300,
    window: Duration::from_secs(600),
};

/// The token exchange's limit per service principal (`grant_type` `token-exchange` of `/auth/token`, section 8):
/// it is taken after a subject token matched a rule and before the token is made, so it counts accepted exchanges
/// (the peer limit counts the refused ones). In memory, per process, as [`SignInLimits`].
#[derive(Debug)]
pub struct ExchangeLimits {
    principals: Mutex<Table<uuid::Uuid>>,
}

impl Default for ExchangeLimits {
    fn default() -> Self {
        Self::new(EXCHANGE_PER_PRINCIPAL)
    }
}

impl ExchangeLimits {
    /// A limit of `per_principal` exchanges.
    #[must_use]
    pub fn new(per_principal: Limit) -> Self {
        Self {
            principals: Mutex::new(Table::new(per_principal)),
        }
    }

    /// Counts an exchange for `principal`, until the [`Counted`] is dropped without [`Counted::keep`].
    ///
    /// # Errors
    /// [`Refused`] ([`Reason::Exchanged`]) when the window is full; nothing is counted then.
    pub fn take(&self, principal: uuid::Uuid) -> Result<Counted<'_>, Refused> {
        self.take_at(principal, Instant::now())
    }

    pub(crate) fn take_at(
        &self,
        principal: uuid::Uuid,
        now: Instant,
    ) -> Result<Counted<'_>, Refused> {
        self.principals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(principal, now)
            .map(|()| Counted {
                limits: self,
                principal,
                at: now,
                kept: false,
            })
            .map_err(|retry_after| Refused {
                reason: Reason::Exchanged,
                retry_after,
            })
    }
}

/// One exchange counted by [`ExchangeLimits::take`]. Dropping it takes that try back, and no other request's: the
/// exchange made no token (the service principal or the rule changed meanwhile, the store failed, or the caller
/// went away and the request was dropped). [`Counted::keep`] leaves it counted.
#[derive(Debug)]
#[must_use = "a counted exchange is taken back when this is dropped"]
pub struct Counted<'a> {
    limits: &'a ExchangeLimits,
    principal: uuid::Uuid,
    at: Instant,
    kept: bool,
}

impl Counted<'_> {
    /// The exchange made its token: the try stays counted until its window ends.
    pub fn keep(mut self) {
        self.kept = true;
    }
}

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        if !self.kept {
            self.limits
                .principals
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .refund_at(&self.principal, self.at);
        }
    }
}

/// The default per principal and compute: 10 statement tokens a minute (HQ14-1; a page mints one each 10
/// minutes, and again after a `401`).
pub const STATEMENT_PER_COMPUTE: Limit = Limit {
    tries: 10,
    window: Duration::from_secs(60),
};

/// The default per principal, all computes together: 120 statement tokens a minute (HQ14-1).
pub const STATEMENT_PER_PRINCIPAL: Limit = Limit {
    tries: 120,
    window: Duration::from_secs(60),
};

/// The default of the principal search: 120 searches in a minute *(mine)*, more than a person typing sends.
pub const PICKER_PER_PRINCIPAL: Limit = Limit {
    tries: 120,
    window: Duration::from_secs(60),
};

/// The statement token's mint limits (`POST .../computes/{compute}/statement-tokens`): tokens per principal and
/// compute, and per principal. Every mint that passes the token's scope check is counted, before the compute is
/// looked up, so a refused or hidden compute costs a try as a minted token does. In memory, per process, as
/// [`SignInLimits`].
#[derive(Debug)]
pub struct StatementLimits {
    computes: Mutex<Table<(uuid::Uuid, uuid::Uuid)>>,
    principals: Mutex<Table<uuid::Uuid>>,
}

impl Default for StatementLimits {
    fn default() -> Self {
        Self::new(STATEMENT_PER_COMPUTE, STATEMENT_PER_PRINCIPAL)
    }
}

impl StatementLimits {
    /// Limits of `per_compute` tokens per principal and compute, and `per_principal` per principal.
    #[must_use]
    pub fn new(per_compute: Limit, per_principal: Limit) -> Self {
        Self {
            computes: Mutex::new(Table::new(per_compute)),
            principals: Mutex::new(Table::new(per_principal)),
        }
    }

    /// Counts a mint by `principal` for `compute`.
    ///
    /// # Errors
    /// [`Refused`] ([`Reason::StatementCompute`] or [`Reason::StatementPrincipal`]) when either window is full;
    /// nothing is counted then.
    pub fn mint(&self, principal: uuid::Uuid, compute: uuid::Uuid) -> Result<(), Refused> {
        self.mint_when(principal, compute, Instant::now)
    }

    /// Reads `clock` under the lock: both tables are written under it, so their tries stay in time order, and an
    /// expired try is never kept behind a newer one.
    fn mint_when(
        &self,
        principal: uuid::Uuid,
        compute: uuid::Uuid,
        clock: impl FnOnce() -> Instant,
    ) -> Result<(), Refused> {
        let mut computes = self.computes.lock().unwrap_or_else(PoisonError::into_inner);
        let now = clock();
        computes
            .take((principal, compute), now)
            .map_err(|retry_after| Refused {
                reason: Reason::StatementCompute,
                retry_after,
            })?;
        let taken = self
            .principals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(principal, now);
        if let Err(retry_after) = taken {
            computes.refund(&(principal, compute));
            return Err(Refused {
                reason: Reason::StatementPrincipal,
                retry_after,
            });
        }
        Ok(())
    }
}

/// The limit of `GET /w/{ws}/principals`: searches per principal, over all of its workspaces and tokens. The route
/// answers any member with at most a few names a request, so without a limit a member could read every name of a
/// large workspace by walking the prefixes. In memory, per process, as [`SignInLimits`].
#[derive(Debug)]
pub struct PickerLimits {
    principals: Mutex<Table<uuid::Uuid>>,
}

impl Default for PickerLimits {
    fn default() -> Self {
        Self::new(PICKER_PER_PRINCIPAL)
    }
}

impl PickerLimits {
    /// A limit of `per_principal` searches.
    #[must_use]
    pub fn new(per_principal: Limit) -> Self {
        Self {
            principals: Mutex::new(Table::new(per_principal)),
        }
    }

    /// Counts a search by `principal`.
    ///
    /// # Errors
    /// [`Refused`] ([`Reason::PickerPrincipal`]) when the window is full; nothing is counted then.
    pub fn search(&self, principal: uuid::Uuid) -> Result<(), Refused> {
        self.search_at(principal, Instant::now())
    }

    pub(crate) fn search_at(&self, principal: uuid::Uuid, now: Instant) -> Result<(), Refused> {
        self.principals
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take(principal, now)
            .map_err(|retry_after| Refused {
                reason: Reason::PickerPrincipal,
                retry_after,
            })
    }
}

fn address_key(email: &str) -> AddressKey {
    Sha256::digest(krishiv_platform_types::names::email_key(email).as_bytes()).into()
}

#[cfg(test)]
mod tests {
    use std::error::Error;
    use std::net::{Ipv4Addr, Ipv6Addr};

    use super::*;

    type TestResult = Result<(), Box<dyn Error>>;

    const ROUTE: &str = "auth.password";
    const MINUTE: Duration = Duration::from_secs(60);

    fn peer_keys(limits: &SignInLimits) -> usize {
        limits
            .peers
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys
            .len()
    }

    fn small() -> SignInLimits {
        let limit = Limit {
            tries: 3,
            window: Duration::from_secs(600),
        };
        SignInLimits::new(limit, limit)
    }

    fn v4(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, last)))
    }

    impl StatementLimits {
        fn mint_at(
            &self,
            principal: uuid::Uuid,
            compute: uuid::Uuid,
            now: Instant,
        ) -> Result<(), Refused> {
            self.mint_when(principal, compute, || now)
        }
    }

    #[test]
    fn the_device_page_limit_says_how_many_minutes_to_wait() {
        let at = |reason, retry_after| Refused {
            reason,
            retry_after,
        };
        assert_eq!(
            at(Reason::Principal, Duration::from_secs(600)).message(),
            "Too many codes that did not match. Wait 10 minutes, then type the code from your terminal again."
        );
        // Rounded up, never "0 minutes".
        assert_eq!(
            at(Reason::Principal, Duration::from_millis(1)).message(),
            "Too many codes that did not match. Wait 1 minute, then type the code from your terminal again."
        );
        assert!(
            at(Reason::Principal, Duration::from_secs(61))
                .message()
                .contains("Wait 2 minutes,")
        );
        // The device page's peer limit speaks of codes too, under the sign-in limits' wire value.
        let peer = at(Reason::DevicePeerAddress, Duration::from_secs(600));
        assert!(
            peer.message()
                .starts_with("Too many codes that did not match.")
        );
        assert_eq!(peer.reason.as_str(), "peer_address");
        assert_eq!(
            at(Reason::Exchanged, Duration::from_secs(61)).message(),
            "Too many tokens exchanged for this service principal. Try again in 2 minutes."
        );
        assert_eq!(
            at(Reason::PeerAddress, Duration::from_secs(600)).message(),
            "Too many sign-in tries. Try again in 10 minutes."
        );
    }

    #[test]
    fn the_try_past_the_limit_is_refused_until_the_oldest_leaves_the_window() -> TestResult {
        let limits = small();
        let start = Instant::now();
        for minute in 0..3 {
            limits.peer_at(ROUTE, v4(1), start + MINUTE * minute)?;
        }
        let refused = limits
            .peer_at(ROUTE, v4(1), start + MINUTE * 3)
            .err()
            .ok_or("the fourth try passed")?;
        assert_eq!(refused.reason, Reason::PeerAddress);
        assert_eq!(refused.retry_after, MINUTE * 7);
        assert_eq!(refused.retry_after_seconds(), 420);
        // A refused try is not counted: at the oldest's end of window one try is free again.
        limits.peer_at(ROUTE, v4(1), start + MINUTE * 10)?;
        assert!(limits.peer_at(ROUTE, v4(1), start + MINUTE * 10).is_err());
        Ok(())
    }

    #[test]
    fn each_route_and_each_peer_has_its_own_count() -> TestResult {
        let limits = small();
        let now = Instant::now();
        for _ in 0..3 {
            limits.peer_at(ROUTE, v4(1), now)?;
        }
        assert!(limits.peer_at(ROUTE, v4(1), now).is_err());
        limits.peer_at("auth.setup", v4(1), now)?;
        limits.peer_at(ROUTE, v4(2), now)?;
        Ok(())
    }

    #[test]
    fn no_peer_address_is_not_counted() -> TestResult {
        let limits = small();
        let now = Instant::now();
        for _ in 0..10 {
            limits.peer_at(ROUTE, None, now)?;
        }
        assert_eq!(peer_keys(&limits), 0);
        Ok(())
    }

    #[test]
    fn an_ipv6_peer_is_counted_by_its_64_and_a_mapped_v4_as_the_v4() -> TestResult {
        let limits = small();
        let now = Instant::now();
        for host in 1..=3_u16 {
            let address = Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0, 0, 0, host);
            limits.peer_at(ROUTE, Some(IpAddr::V6(address)), now)?;
        }
        let other_host = Ipv6Addr::new(0x2001, 0xdb8, 0, 1, 0xffff, 1, 2, 3);
        assert!(
            limits
                .peer_at(ROUTE, Some(IpAddr::V6(other_host)), now)
                .is_err()
        );
        let other_net = Ipv6Addr::new(0x2001, 0xdb8, 0, 2, 0, 0, 0, 1);
        limits.peer_at(ROUTE, Some(IpAddr::V6(other_net)), now)?;

        for _ in 0..3 {
            limits.peer_at(ROUTE, v4(9), now)?;
        }
        let mapped = Ipv4Addr::new(192, 0, 2, 9).to_ipv6_mapped();
        assert!(
            limits
                .peer_at(ROUTE, Some(IpAddr::V6(mapped)), now)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn an_address_is_counted_by_its_email_key_and_cleared_by_a_success() -> TestResult {
        let limits = small();
        let now = Instant::now();
        limits.address_at(ROUTE, "Ada@Example.org", now)?;
        limits.address_at(ROUTE, "ada@example.org", now)?;
        limits.address_at(ROUTE, "ADA@EXAMPLE.ORG", now)?;
        let refused = limits
            .address_at(ROUTE, "ada@example.org", now)
            .err()
            .ok_or("the fourth try passed")?;
        assert_eq!(refused.reason, Reason::AddressTried);
        limits.address_at(ROUTE, "grace@example.org", now)?;
        limits.succeeded(ROUTE, "Ada@example.org");
        limits.address_at(ROUTE, "ada@example.org", now)?;
        Ok(())
    }

    #[test]
    fn a_full_table_drops_spent_keys_then_the_stalest() -> TestResult {
        let limit = Limit {
            tries: 1,
            window: MINUTE,
        };
        let mut table: Table<u32> = Table::new(limit);
        let start = Instant::now();
        let full = u32::try_from(MAX_KEYS)?;
        let take = |table: &mut Table<u32>, key, at| {
            table
                .take(key, at)
                .map_err(|wait| format!("key {key} refused for {wait:?}"))
        };
        for key in 0..full {
            take(&mut table, key, start)?;
        }
        // Key 0 tried again later: it is the freshest, so it survives the drop below.
        let later = start + Duration::from_secs(30);
        table.keys.insert(0, Tries(VecDeque::from([later])));
        take(&mut table, full, later)?;
        assert_eq!(table.keys.len(), MAX_KEYS);
        assert!(table.keys.contains_key(&0));
        assert!(table.keys.contains_key(&full));
        // Past the window every key is spent: one drop empties the table but the new key.
        take(&mut table, full + 1, start + MINUTE * 2)?;
        assert_eq!(table.keys.len(), 1);
        Ok(())
    }

    #[test]
    fn a_refusal_answers_429_rate_limited_with_retry_after() {
        let response = Refused {
            reason: Reason::AddressTried,
            retry_after: Duration::from_millis(1_500),
        }
        .into_response();
        assert_eq!(response.status().as_u16(), 429);
        assert_eq!(
            response.headers().get(RETRY_AFTER),
            Some(&HeaderValue::from(2_u64))
        );
        let at_once = Refused {
            reason: Reason::PeerAddress,
            retry_after: Duration::ZERO,
        };
        assert_eq!(at_once.retry_after_seconds(), 1);
    }

    #[test]
    fn device_lookups_count_failures_per_principal_and_per_peer() {
        let limits = DeviceLimits::new(
            Limit {
                tries: 2,
                window: MINUTE,
            },
            Limit {
                tries: 3,
                window: MINUTE,
            },
        );
        let (me, other) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let peer = Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)));
        let now = Instant::now();
        // A found lookup is taken back: any number of them pass.
        for _ in 0..5 {
            assert_eq!(limits.lookup_at(me, peer, now), Ok(()));
            limits.found(me, peer);
        }
        assert_eq!(limits.lookup_at(me, peer, now), Ok(()));
        assert_eq!(limits.lookup_at(me, peer, now), Ok(()));
        let refused = limits.lookup_at(me, peer, now).map_err(|r| r.reason);
        assert_eq!(
            refused,
            Err(Reason::Principal),
            "the third failure of one principal"
        );
        // The refused one was not counted at the peer: one more principal gets one more lookup there.
        assert_eq!(limits.lookup_at(other, peer, now), Ok(()));
        let refused = limits.lookup_at(other, peer, now).map_err(|r| r.reason);
        assert_eq!(
            refused,
            Err(Reason::DevicePeerAddress),
            "the fourth failure from one peer"
        );
        // The principal refused at the peer was not counted either.
        assert_eq!(limits.lookup_at(other, None, now), Ok(()));
        assert_eq!(
            limits.lookup_at(me, peer, now + MINUTE),
            Ok(()),
            "the window passed"
        );
    }

    /// Takes a try of `principal` at `now` and keeps it, as an exchange that made its token does.
    fn kept(limits: &ExchangeLimits, principal: uuid::Uuid, now: Instant) -> Result<(), Reason> {
        limits
            .take_at(principal, now)
            .map(Counted::keep)
            .map_err(|r| r.reason)
    }

    #[test]
    fn an_exchange_counts_per_principal_and_a_dropped_one_is_given_back() {
        let limits = ExchangeLimits::new(Limit {
            tries: 2,
            window: MINUTE,
        });
        let (me, other) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let now = Instant::now();
        let first = limits.take_at(me, now);
        assert!(first.is_ok());
        assert_eq!(kept(&limits, me, now), Ok(()));
        assert_eq!(
            kept(&limits, me, now),
            Err(Reason::Exchanged),
            "the third of one principal"
        );
        assert_eq!(Reason::Exchanged.as_str(), "principal");
        assert_eq!(kept(&limits, other, now), Ok(()), "another principal");
        drop(first);
        assert_eq!(kept(&limits, me, now), Ok(()), "a drop gives one back");
        assert_eq!(kept(&limits, me, now), Err(Reason::Exchanged), "only one");
        assert_eq!(kept(&limits, me, now + MINUTE), Ok(()), "the window passed");
    }

    #[test]
    fn a_refunded_request_takes_back_only_its_own_try() -> TestResult {
        let limits = SignInLimits::new(
            Limit {
                tries: 2,
                window: MINUTE,
            },
            PER_ADDRESS,
        );
        let start = Instant::now();
        let second = Duration::from_secs(1);
        // A is counted, then B, then A is taken back: B's try stays, so the window holds B and C only.
        let a = limits.peer_at(ROUTE, v4(1), start)?;
        limits.peer_at(ROUTE, v4(1), start + second)?;
        limits.peer_refund(a);
        limits.peer_at(ROUTE, v4(1), start + 2 * second)?;
        // A minute after A, B and C are still in the window: D must wait.
        assert!(limits.peer_at(ROUTE, v4(1), start + MINUTE).is_err(), "D");
        limits.peer_at(ROUTE, v4(1), start + second + MINUTE)?;
        Ok(())
    }

    #[test]
    fn a_dropped_exchange_takes_back_only_its_own_try() {
        let limits = ExchangeLimits::new(Limit {
            tries: 2,
            window: MINUTE,
        });
        let me = uuid::Uuid::new_v4();
        let start = Instant::now();
        let second = Duration::from_secs(1);
        // A is counted, then B, then A fails: B's try stays, so the window holds B and the next one only.
        let a = limits.take_at(me, start);
        assert!(a.is_ok(), "A");
        assert_eq!(kept(&limits, me, start + second), Ok(()), "B");
        drop(a);
        assert_eq!(
            kept(&limits, me, start + 2 * second),
            Ok(()),
            "C, in A's place"
        );
        // A minute after A, B and C are still in the window: D must wait.
        assert_eq!(
            kept(&limits, me, start + MINUTE),
            Err(Reason::Exchanged),
            "B and C fill the window"
        );
        assert_eq!(
            kept(&limits, me, start + second + MINUTE),
            Ok(()),
            "B left the window"
        );
    }

    #[test]
    fn act_as_counts_unverified_peers_and_verified_members() {
        let limits = ActAsLimits::new(
            Limit {
                tries: 2,
                window: MINUTE,
            },
            Limit {
                tries: 3,
                window: MINUTE,
            },
        );
        let member = uuid::Uuid::new_v4();
        let peer = Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7)));
        let now = Instant::now();
        // Verified assertions are taken back at the peer: only the member's limit holds them.
        for _ in 0..3 {
            assert_eq!(limits.peer_at(peer, now), Ok(()));
            assert_eq!(limits.verified_at(peer, member, now), Ok(()));
        }
        assert_eq!(limits.peer_at(peer, now), Ok(()));
        assert_eq!(
            limits.verified_at(peer, member, now),
            Err(ActAsLimit::Member),
            "the fourth verified assertion of one member"
        );
        // Unverified ones count at the peer.
        assert_eq!(limits.peer_at(peer, now), Ok(()));
        assert_eq!(limits.peer_at(peer, now), Ok(()));
        assert_eq!(
            limits.peer_at(peer, now),
            Err(ActAsLimit::PeerAddress),
            "the third unverified assertion from one peer"
        );
        assert_eq!(limits.peer_at(None, now), Ok(()), "no address, no count");
        assert_eq!(
            limits.peer_at(peer, now + MINUTE),
            Ok(()),
            "the window passed"
        );
        assert_eq!(ActAsLimit::PeerAddress.as_str(), "peer_address");
        assert_eq!(ActAsLimit::Member.as_str(), "member");
    }

    #[test]
    fn statement_mints_count_per_compute_and_per_principal() {
        let limits = StatementLimits::new(
            Limit {
                tries: 2,
                window: MINUTE,
            },
            Limit {
                tries: 3,
                window: MINUTE,
            },
        );
        let (me, other) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
        let (one, two, three) = (
            uuid::Uuid::now_v7(),
            uuid::Uuid::now_v7(),
            uuid::Uuid::now_v7(),
        );
        let now = Instant::now();
        assert_eq!(limits.mint_at(me, one, now), Ok(()));
        assert_eq!(limits.mint_at(me, one, now), Ok(()));
        let refused = limits.mint_at(me, one, now);
        assert_eq!(
            refused.map_err(|r| r.reason),
            Err(Reason::StatementCompute),
            "the third token of one compute"
        );
        assert_eq!(limits.mint_at(me, two, now), Ok(()));
        let refused = limits.mint_at(me, three, now);
        assert_eq!(
            refused.map_err(|r| r.reason),
            Err(Reason::StatementPrincipal),
            "the fourth token of one principal"
        );
        // The refused one was not counted at its compute: once the window passes, three takes two.
        assert_eq!(
            limits.mint_at(other, three, now),
            Ok(()),
            "another principal"
        );
        let later = now + MINUTE;
        assert_eq!(limits.mint_at(me, three, later), Ok(()));
        assert_eq!(limits.mint_at(me, three, later), Ok(()));
    }

    /// Two mints at once: read before the lock, the later time could be written first.
    #[test]
    fn a_statement_mint_reads_the_clock_under_the_lock() {
        let limits = StatementLimits::default();
        let mut held = false;
        let taken = limits.mint_when(uuid::Uuid::now_v7(), uuid::Uuid::now_v7(), || {
            held = limits.computes.try_lock().is_err();
            Instant::now()
        });
        assert_eq!(taken, Ok(()));
        assert!(held, "the clock was read without the lock");
    }

    #[test]
    fn a_statement_limit_says_how_many_seconds_to_wait() {
        let refused = Refused {
            reason: Reason::StatementCompute,
            retry_after: Duration::from_millis(41_200),
        };
        assert_eq!(
            refused.message(),
            "Too many statement tokens. Wait 42 seconds, then try again."
        );
        assert_eq!(refused.reason.as_str(), "compute");
        assert_eq!(Reason::StatementPrincipal.as_str(), "principal");
    }

    #[test]
    fn searches_count_per_principal() {
        let limits = PickerLimits::new(Limit {
            tries: 2,
            window: MINUTE,
        });
        let (me, other) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let now = Instant::now();
        assert_eq!(limits.search_at(me, now), Ok(()));
        assert_eq!(limits.search_at(me, now), Ok(()));
        let refused = Refused {
            reason: Reason::PickerPrincipal,
            retry_after: MINUTE,
        };
        assert_eq!(limits.search_at(me, now), Err(refused));
        assert_eq!(refused.reason.as_str(), "principal");
        assert_eq!(
            refused.message(),
            "Too many searches. Wait, then try again."
        );
        assert_eq!(limits.search_at(other, now), Ok(()), "another principal");
        assert_eq!(
            limits.search_at(me, now + MINUTE),
            Ok(()),
            "the window passed"
        );
    }
}
