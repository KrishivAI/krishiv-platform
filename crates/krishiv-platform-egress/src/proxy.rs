// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The listeners of the attached sandboxes.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use krishiv_platform_outbound::{CidrError, Dial, Resolve};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinSet;

use crate::PROXY_PORT;
use crate::connection::{Caller, LOOKUPS};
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
    #[error("the sandbox's address {0} is the proxy's own")]
    OwnAddress(IpAddr),
    #[error("listen on {0}: {1}")]
    Listen(SocketAddr, #[source] io::Error),
}

/// One attached sandbox. Dropping it closes its ports and its connections.
struct Open {
    attachment: Attachment,
    closed: Vec<String>,
    /// Dropped, it tells every port to stop.
    stop: watch::Sender<()>,
    listeners: JoinSet<()>,
}

impl Open {
    /// Closes the ports and the connections. They are closed when this returns, so the address can be another
    /// sandbox's.
    async fn close(self) {
        let Self {
            stop,
            mut listeners,
            ..
        } = self;
        drop(stop);
        while listeners.join_next().await.is_some() {}
    }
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
        for (id, gone) in self.open.extract_if(.., |id, open| !stays(id, open)) {
            gone.close().await;
            tracing::info!(sandbox = %id, "detached");
        }
        let mut applied = Applied {
            run: wanted.run.clone(),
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

    /// Closes the ports and the connections of every sandbox.
    pub async fn close(&mut self) {
        while let Some((id, gone)) = self.open.pop_first() {
            gone.close().await;
            tracing::info!(sandbox = %id, "detached");
        }
    }

    async fn attach(
        &self,
        id: &str,
        attachment: &Attachment,
        closed: &[String],
    ) -> Result<Open, AttachError> {
        let sandbox = attachment.sandbox.to_canonical();
        if sandbox == attachment.listen.to_canonical() {
            return Err(AttachError::OwnAddress(sandbox));
        }
        let caller = Arc::new(Caller {
            sandbox: id.to_owned(),
            rules: Rules::new(&attachment.policy, closed)?,
            resolver: Arc::clone(&self.resolver),
            lookups: Arc::new(Semaphore::new(LOOKUPS)),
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
        let (stop, stopped) = watch::channel(());
        let mut listeners = JoinSet::new();
        for (listener, forward) in bound {
            let port = Port {
                listener,
                sandbox,
                caller: Arc::clone(&caller),
                forward: forward.map(Arc::new),
                free: Arc::clone(&free),
            };
            listeners.spawn(port.serve(stopped.clone()));
        }
        Ok(Open {
            attachment: attachment.clone(),
            closed: closed.to_vec(),
            stop,
            listeners,
        })
    }
}

/// One port of one sandbox.
struct Port {
    listener: TcpListener,
    /// The one address that may call.
    sandbox: IpAddr,
    caller: Arc<Caller>,
    /// Where it leads; `None` is the proxy's own port.
    forward: Option<Arc<Forward>>,
    free: Arc<Semaphore>,
}

impl Port {
    /// Takes connections until `stopped`'s sender is gone, then ends them all and waits for them.
    async fn serve(self, mut stopped: watch::Receiver<()>) {
        let mut connections = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = stopped.changed() => break,
                accepted = self.listener.accept() => match accepted {
                    Ok((stream, peer)) => self.take(&mut connections, stream, peer),
                    // Out of descriptors, most likely: wait for some to be closed.
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                },
                Some(_) = connections.join_next() => {}
            }
        }
        drop(self.listener);
        connections.shutdown().await;
    }

    fn take(&self, connections: &mut JoinSet<()>, stream: TcpStream, peer: SocketAddr) {
        let sandbox = &self.caller.sandbox;
        if peer.ip().to_canonical() != self.sandbox {
            tracing::warn!(%sandbox, %peer, "a caller that is not the sandbox");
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
