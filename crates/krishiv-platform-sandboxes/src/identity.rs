// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The files of a sandbox's identity directory: whose rights its code has, and where it uses them.
//!
//! Each call asks again whether the owner may still run the sandbox, and only then makes a token. The endpoints come
//! from the configuration each time too, so a sandbox follows a port that changed.
//!
//! - `token`: the workspace token. A Git operation gets none: it has no compute.
//! - `endpoints.json`: the services, by name where the sandbox has a hosts file, by address where it has none.
//! - `trust.pem`: the install's own roots. The agent adds the public roots of the image.
//! - `internal-token`: nobody gets one. It is for code that reads secrets through a compute, and no workspace setting
//!   allows that yet. Its file is deleted each time, so none stays from another version.

use std::collections::BTreeMap;
use std::fmt;
use std::net::Ipv6Addr;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use krishiv_platform_api::sandboxes::RequestedBy;
use krishiv_platform_sandbox_backend::InCellEndpoint;
use krishiv_sandbox_protocol::{Endpoints, FileName, Sensitive, ServiceEndpoint, ServiceKind};

use crate::row::{Row, parse_requested_by};
use crate::seams::{Identities, IdentityError, IdentityFiles, SeamFuture};

/// How often the files are made again, and so how long an owner who lost their access keeps a sandbox at most, next to
/// the events that say so at once.
const RENEW: SignedDuration = SignedDuration::from_mins(5);

/// Whether a sandbox's owner may still run it.
pub trait Owners: Send + Sync + 'static {
    /// Checks the owner of `sandbox` now: their standing in the workspace, and their right to use the compute.
    ///
    /// [`IdentityError::Refused`] ends the sandbox, so it is only for a clear no. What could not be decided is
    /// [`IdentityError::Unavailable`].
    fn may_run<'a>(
        &'a self,
        sandbox: &'a Row,
        by: &'a RequestedBy,
    ) -> SeamFuture<'a, (), IdentityError>;
}

impl fmt::Debug for dyn Owners {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Owners")
    }
}

/// A workspace token.
#[derive(Debug)]
pub struct WorkspaceToken {
    /// Its text.
    pub text: Sensitive,
    /// When it stops being good.
    pub expires_at: Timestamp,
}

/// Makes the workspace tokens of sandboxes.
pub trait Tokens: Send + Sync + 'static {
    /// A token with the rights of the owner of `sandbox`, for its compute and what `by` says it is for. The owner was
    /// checked just before.
    fn workspace_token<'a>(
        &'a self,
        sandbox: &'a Row,
        by: &'a RequestedBy,
        now: Timestamp,
    ) -> SeamFuture<'a, WorkspaceToken, IdentityError>;
}

impl fmt::Debug for dyn Tokens {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Tokens")
    }
}

/// A service that sandboxes may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    /// Which one.
    pub kind: ServiceKind,
    /// Where it is, as the sandbox's network has it.
    pub at: InCellEndpoint,
    /// The scheme of its address, such as `sc`.
    pub scheme: &'static str,
    /// What follows the port, such as `/;use_ssl=true`. Usually empty.
    pub rest: &'static str,
}

/// What the files say about this install.
#[derive(Debug, Clone)]
pub struct IdentityConfig {
    /// The services of notebooks and runs. The same list gives the network its in-cell endpoints.
    pub services: Vec<Service>,
    /// The services of Git operations.
    pub git_services: Vec<Service>,
    /// The install's own certificate roots, in PEM.
    pub trust: Arc<str>,
    /// The backends whose sandboxes have no hosts file of their own. Their endpoints are addresses.
    pub without_hosts_file: Vec<String>,
}

/// The real [`Identities`].
#[derive(Debug)]
pub struct IdentityMaker {
    owners: Arc<dyn Owners>,
    tokens: Arc<dyn Tokens>,
    config: IdentityConfig,
}

impl IdentityMaker {
    /// Makes files with these.
    #[must_use]
    pub fn new(owners: Arc<dyn Owners>, tokens: Arc<dyn Tokens>, config: IdentityConfig) -> Self {
        Self {
            owners,
            tokens,
            config,
        }
    }

    async fn make(&self, sandbox: &Row, now: Timestamp) -> Result<IdentityFiles, IdentityError> {
        let by = parse_requested_by(&sandbox.requested_by).map_err(unavailable)?;
        self.owners.may_run(sandbox, &by).await?;

        let mut renew_at = now + RENEW;
        let mut remove = vec![name("internal-token")?];
        let mut files = BTreeMap::from([
            (name("endpoints.json")?, self.endpoints(sandbox, &by)?),
            (name("trust.pem")?, Sensitive::new(&*self.config.trust)),
        ]);
        // No wildcard: a new kind of sandbox does not get a token until someone says so here.
        match &by {
            // An ingest reads a source outside the cell: no token of the platform is ever put into it.
            RequestedBy::GitOperation { .. } | RequestedBy::Ingest { .. } => {
                remove.push(name("token")?);
            }
            RequestedBy::Notebook(_) | RequestedBy::Run { .. } | RequestedBy::Route { .. } => {
                if sandbox.compute.is_none() {
                    return Err(unavailable("the sandbox has no compute"));
                }
                let token = self.tokens.workspace_token(sandbox, &by, now).await?;
                let left = token.expires_at.duration_since(now);
                if left <= SignedDuration::ZERO {
                    return Err(unavailable("the new token has already expired"));
                }
                renew_at = renew_at.min(now + left / 2);
                files.insert(name("token")?, token.text);
            }
        }
        Ok(IdentityFiles {
            files,
            remove,
            renew_at,
        })
    }

    fn endpoints(&self, sandbox: &Row, by: &RequestedBy) -> Result<Sensitive, IdentityError> {
        let services: Vec<&Service> = match by {
            RequestedBy::GitOperation { .. } => self.config.git_services.iter().collect(),
            RequestedBy::Ingest { .. } => Vec::new(),
            RequestedBy::Notebook(_) | RequestedBy::Run { .. } => {
                self.config.services.iter().collect()
            }
            // The routes it names and nothing else, as its network has them.
            RequestedBy::Route { routes, .. } => self
                .config
                .services
                .iter()
                .filter(|service| {
                    routes
                        .iter()
                        .any(|route| route.endpoint() == service.at.name)
                })
                .collect(),
        };
        let backend = sandbox
            .backend
            .as_ref()
            .ok_or_else(|| unavailable("the sandbox has no backend"))?;
        let by_address = self.config.without_hosts_file.contains(backend);
        let list = services.into_iter().map(|service| ServiceEndpoint {
            kind: service.kind,
            url: url(service, by_address),
        });
        let text = Endpoints::new(list.collect()).and_then(|e| e.encode());
        text.map(Sensitive::new).map_err(unavailable)
    }
}

impl Identities for IdentityMaker {
    fn check<'a>(&'a self, sandbox: &'a Row) -> SeamFuture<'a, (), IdentityError> {
        Box::pin(async move {
            let by = parse_requested_by(&sandbox.requested_by).map_err(unavailable)?;
            self.owners.may_run(sandbox, &by).await
        })
    }

    fn files<'a>(
        &'a self,
        sandbox: &'a Row,
        now: Timestamp,
    ) -> SeamFuture<'a, IdentityFiles, IdentityError> {
        Box::pin(self.make(sandbox, now))
    }
}

fn url(service: &Service, by_address: bool) -> String {
    let Service {
        at, scheme, rest, ..
    } = service;
    let host = if by_address { &at.host } else { &at.name };
    if host.parse::<Ipv6Addr>().is_ok() {
        format!("{scheme}://[{host}]:{}{rest}", at.port)
    } else {
        format!("{scheme}://{host}:{}{rest}", at.port)
    }
}

fn name(text: &str) -> Result<FileName, IdentityError> {
    text.parse().map_err(unavailable)
}

fn unavailable(why: impl fmt::Display) -> IdentityError {
    IdentityError::Unavailable(why.to_string())
}

#[cfg(test)]
mod tests {
    mod cases;
}
