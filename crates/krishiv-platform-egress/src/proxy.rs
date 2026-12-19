// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The listeners of the attached sandboxes.

use std::collections::BTreeMap;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_outbound::{Cidr, CidrError, Dial, Resolve};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::PROXY_PORT;
use crate::connection::Caller;
use crate::rules::Rules;
use crate::wanted::{Applied, Attachment, Forward, Wanted};

/// The most connections one sandbox holds at a time, over all its ports. One more is closed at once.
const CONNECTIONS: usize = 256;

/// Why a sandbox's ports are not open.
#[derive(Debug, thiserror::Error)]
enum AttachError {
    #[error(transparent)]
    Range(#[from] CidrError),
    #[error("a forward on the proxy's own port {PROXY_PORT}")]
    ProxyPort,
    #[error("listen on {0}: {1}")]
    Listen(SocketAddr, #[source] io::Error),
}

/// One attached sandbox. Dropping it closes its ports and its connections.
struct Open {
    attachment: Attachment,
    closed: Vec<String>,
    listeners: JoinSet<()>,
}

/// The proxy: the open ports of every attached sandbox.
pub struct Proxy {
    resolver: Arc<dyn Resolve>,
    dial: Arc<dyn Dial>,
    open: BTreeMap<String, Open>,
}

impl std::fmt::Debug for Proxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proxy")
            .field("open", &self.open.keys())
            .finish_non_exhaustive()
    }
}

impl Proxy {
    /// A proxy with nothing attached.
    #[must_use]
    pub fn new(resolver: Arc<dyn Resolve>, dial: Arc<dyn Dial>) -> Self {
        Self {
            resolver,
            dial,
            open: BTreeMap::new(),
        }
    }

    /// Opens and closes ports until they are as `wanted` says. A sandbox that did not change keeps its connections; one
    /// that did loses them, so no connection outlives the policy that allowed it.
    pub async fn apply(&mut self, wanted: &Wanted) -> Applied {
        let stays = |id: &String, open: &Open| {
            wanted.sandboxes.get(id) == Some(&open.attachment) && wanted.closed == open.closed
        };
        for (id, mut gone) in self.open.extract_if(.., |id, open| !stays(id, open)) {
            // Waits for the tasks to end, so the ports can be bound again.
            gone.listeners.shutdown().await;
            tracing::info!(sandbox = %id, "detached");
        }
        let mut applied = Applied {
            version: wanted.version,
            ..Applied::default()
        };
        for (id, attachment) in &wanted.sandboxes {
            if !self.open.contains_key(id) {
                match self.attach(id, attachment, &wanted.closed).await {
                    Ok(open) => {
                        tracing::info!(sandbox = %id, listen = %attachment.listen, "attached");
                        self.open.insert(id.clone(), open);
                    }
                    Err(error) => {
                        applied.failed.insert(id.clone(), error.to_string());
                        continue;
                    }
                }
            }
            applied.open.insert(id.clone());
        }
        applied
    }

    async fn attach(
        &self,
        id: &str,
        attachment: &Attachment,
        closed: &[String],
    ) -> Result<Open, AttachError> {
        let network: Cidr = attachment.network.parse()?;
        let caller = Arc::new(Caller {
            sandbox: id.to_owned(),
            rules: Rules::new(&attachment.policy, closed)?,
            resolver: Arc::clone(&self.resolver),
            dial: Arc::clone(&self.dial),
        });
        if attachment.forwards.contains_key(&PROXY_PORT) {
            return Err(AttachError::ProxyPort);
        }
        let free = Arc::new(Semaphore::new(CONNECTIONS));
        // Every port is bound before one is served: a sandbox has all of them or none.
        let mut bound = Vec::new();
        let forwards = attachment
            .forwards
            .iter()
            .map(|(port, to)| (*port, Some(to)));
        for (port, forward) in std::iter::once((PROXY_PORT, None)).chain(forwards) {
            let address = SocketAddr::new(attachment.listen, port);
            let listener = TcpListener::bind(address)
                .await
                .map_err(|e| AttachError::Listen(address, e))?;
            bound.push((listener, forward.cloned()));
        }
        let mut listeners = JoinSet::new();
        for (listener, forward) in bound {
            let port = Port {
                listener,
                network,
                caller: Arc::clone(&caller),
                forward: forward.map(Arc::new),
                free: Arc::clone(&free),
            };
            listeners.spawn(port.serve());
        }
        Ok(Open {
            attachment: attachment.clone(),
            closed: closed.to_vec(),
            listeners,
        })
    }
}

/// One port of one sandbox.
struct Port {
    listener: TcpListener,
    network: Cidr,
    caller: Arc<Caller>,
    /// Where it leads; `None` is the proxy's own port.
    forward: Option<Arc<Forward>>,
    free: Arc<Semaphore>,
}

impl Port {
    async fn serve(self) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, peer)) => self.take(&mut connections, stream, peer),
                    // Out of descriptors, most likely: wait for some to be closed.
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
    }

    fn take(&self, connections: &mut JoinSet<()>, stream: TcpStream, peer: SocketAddr) {
        let sandbox = &self.caller.sandbox;
        if !self.network.contains(peer.ip()) {
            tracing::warn!(%sandbox, %peer, "a caller from outside the sandbox's network");
            return;
        }
        let Ok(permit) = Arc::clone(&self.free).try_acquire_owned() else {
            tracing::warn!(%sandbox, "too many connections");
            return;
        };
        let caller = Arc::clone(&self.caller);
        let forward = self.forward.clone();
        connections.spawn(async move {
            match forward {
                Some(forward) => caller.forward(&forward, stream).await,
                None => caller.serve(stream).await,
            }
            drop(permit);
        });
    }
}
