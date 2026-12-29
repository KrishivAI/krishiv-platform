// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The production [`ReadyProbe`]: the member's admin service (`krishiv.admin.v1` on its admin port) over TLS, with
//! `platformd`'s program certificate presented and the member's server certificate checked under the install root
//! **and the member's own name** ([`server_name`], the only DNS name of the certificate the start path issues it),
//! so an address that answers with another member's certificate, or with none, is unreported.
//!
//! One probe is the member's TLS material, `GetReadiness` then `GetVersion`, each bounded by [`PROBE_BOUND`]. The readings:
//! - not ready, no answer, a TLS failure (the server's name included), a refusal: `None` (unreported; the member
//!   stays `starting`, or keeps its state);
//! - `GetVersion` with a member id (`admin_v1_revision` 6 and up, CM-E1): that id; an empty or malformed one is a
//!   report of no member (answered wrong: the member fails);
//! - `GetVersion` below revision 6 (no member id field): **below the floor**, identified by the pinned name the
//!   TLS check verified (computes spec CS17, until CM-E1 ships), so the report is the expected member. Without TLS
//!   there is no pinned name and the answer is unreported.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_engine_client::{AdminClient, TlsMaterial};
use krishiv_platform_store::queue::housekeeping::BoxFuture;
use uuid::Uuid;

use super::{Identity, MemberId, ReadyProbe};

/// How long each of the probe's calls may take.
pub const PROBE_BOUND: Duration = Duration::from_secs(2);

/// The DNS name of member `member`'s server certificate: what the start path issues it and what every caller of
/// the member checks.
#[must_use]
pub fn server_name(member: MemberId) -> String {
    format!("m-{}", member.0)
}

/// Where the probe's TLS material for a member comes from, asked at each probe so a renewed program certificate is
/// presented: the install root as `ca_pem`, the program certificate that member takes and its key; its `domain` is
/// replaced by the member's [`server_name`]. `None` (no authority yet, or which certificate the member takes is not
/// known) or no answer within [`PROBE_BOUND`]: the probe is unreported.
pub type ProbeTls = Arc<dyn Fn(MemberId) -> BoxFuture<'static, Option<TlsMaterial>> + Send + Sync>;

/// The admin service probe (see the module doc).
#[derive(Clone)]
pub struct AdminProbe {
    tls: Option<ProbeTls>,
    /// Members are started with no member id, so an empty report says nothing about who answered.
    unnamed_members: bool,
}

impl std::fmt::Debug for AdminProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdminProbe")
            .field("tls", &self.tls.is_some())
            .finish()
    }
}

impl AdminProbe {
    /// A probe presenting `tls`'s material.
    #[must_use]
    pub fn new(tls: ProbeTls) -> Self {
        Self {
            tls: Some(tls),
            unnamed_members: false,
        }
    }

    /// For members started with no member id (engine need CM-E1 off): an engine that reports ids then answers
    /// an empty one, and the name its certificate proved is the identity.
    #[must_use]
    pub fn with_unnamed_members(mut self) -> Self {
        self.unnamed_members = true;
        self
    }

    /// A probe without TLS (a member started without a certificate, tests): never the below-the-floor reading.
    #[must_use]
    pub fn plain() -> Self {
        Self {
            tls: None,
            unnamed_members: false,
        }
    }
}

impl ReadyProbe for AdminProbe {
    async fn probe(&self, admin: SocketAddr, member: MemberId) -> Option<Identity> {
        let tls = match &self.tls {
            Some(source) => {
                let mut material = tokio::time::timeout(PROBE_BOUND, source(member))
                    .await
                    .ok()??;
                material.domain = server_name(member);
                Some(material)
            }
            None => None,
        };
        let client = AdminClient::connect_lazy(&admin.to_string(), tls.as_ref()).ok()?;
        let ready = tokio::time::timeout(PROBE_BOUND, client.ready()).await;
        if !matches!(ready, Ok(Ok(true))) {
            return None;
        }
        let version = tokio::time::timeout(PROBE_BOUND, client.version())
            .await
            .ok()?
            .ok()?;
        let unnamed = self.unnamed_members && tls.is_some();
        let reported = match version.member_id {
            Some(text) if unnamed && text.is_empty() => Some(member),
            Some(text) => Uuid::parse_str(&text).ok().map(MemberId),
            // Below the floor: the verified name is the identity; with no TLS nothing was verified.
            None if tls.is_some() => Some(member),
            None => return None,
        };
        Some(Identity { member: reported })
    }
}
