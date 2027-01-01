// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The program: its two listeners and the key loader.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderValue;
use krishiv_platform_http::FrameConfig;
use krishiv_platform_kernel_relay::{NotebookFiles, ServiceConfig, TicketKeys, service};
use krishiv_platform_telemetry::metrics::Metrics;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::config::{ConfigError, DataplaneConfig};
use crate::keys::{KeyLoader, Pace};
use crate::listener::{Limits, serve};
use crate::ops;

/// The ops listener's bounds: a few probes and scrapes at once, each short.
pub(crate) const OPS_LIMITS: Limits = Limits {
    connections: 32,
    header: Duration::from_secs(10),
    answer: Duration::from_secs(10),
    stop: Duration::from_secs(1),
};

/// Why the program does not start.
#[derive(Debug, thiserror::Error)]
pub enum BindError {
    /// The configuration is not usable.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// An address cannot be listened on.
    #[error("cannot listen on {address}: {source}")]
    Listen {
        /// The address.
        address: SocketAddr,
        /// Why.
        source: io::Error,
    },
}

/// The program, bound to its addresses and not serving yet.
pub struct Dataplane {
    config: DataplaneConfig,
    origin: HeaderValue,
    files: Arc<dyn NotebookFiles>,
    relay: (TcpListener, SocketAddr),
    ops: (TcpListener, SocketAddr),
}

impl std::fmt::Debug for Dataplane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dataplane")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

pub(crate) async fn listen(address: SocketAddr) -> Result<(TcpListener, SocketAddr), BindError> {
    let failed = |source| BindError::Listen { address, source };
    let listener = TcpListener::bind(address).await.map_err(failed)?;
    let bound = listener.local_addr().map_err(failed)?;
    Ok((listener, bound))
}

impl Dataplane {
    /// Binds both listeners.
    ///
    /// # Errors
    /// [`BindError`]: the origin is not usable, or an address is taken.
    pub async fn bind(
        config: DataplaneConfig,
        files: Arc<dyn NotebookFiles>,
    ) -> Result<Self, BindError> {
        Ok(Self {
            origin: config.origin()?,
            relay: listen(config.listen).await?,
            ops: listen(config.ops_listen).await?,
            files,
            config,
        })
    }

    /// Where the relay listens.
    #[must_use]
    pub const fn address(&self) -> SocketAddr {
        self.relay.1
    }

    /// Where the ops routes are served.
    #[must_use]
    pub const fn ops_address(&self) -> SocketAddr {
        self.ops.1
    }

    /// Serves until `shutdown` ends and the running requests are over, or the stop timeout is. The ops listener is the
    /// last to go, so that a probe sees `not ready` during the stop.
    pub async fn run(self, shutdown: impl Future<Output = ()>) {
        let config = self.config;
        let metrics = Arc::new(Metrics::default());
        let keys = Arc::new(TicketKeys::new());
        let (ready, is_ready) = watch::channel(false);
        let (stop, stopping) = watch::channel(false);
        let (stop_ops, stopping_ops) = watch::channel(false);

        let relay = service(
            self.files,
            Arc::clone(&keys),
            ServiceConfig {
                console_origin: self.origin,
                frame: FrameConfig {
                    deadline: config.request_deadline(),
                    metrics: Arc::clone(&metrics),
                    ..FrameConfig::default()
                },
            },
        );
        let limits = Limits {
            connections: config.max_connections,
            header: config.header_timeout(),
            answer: config.answer_timeout(),
            stop: config.stop_timeout(),
        };
        let ops = ops::routes(is_ready, stopping.clone(), metrics);
        let loader = KeyLoader::new(config.platformd_socket.clone(), keys, ready, Pace::PROGRAM);

        let serving = async {
            let signal = async {
                shutdown.await;
                let _ = stop.send(true);
            };
            tokio::join!(signal, serve(self.relay.0, relay, limits, stopping));
            let _ = stop_ops.send(true);
        };
        let beside = async {
            tokio::join!(serve(self.ops.0, ops, OPS_LIMITS, stopping_ops), serving);
        };
        tokio::select! {
            () = beside => {}
            () = loader.run() => {}
        }
    }
}
