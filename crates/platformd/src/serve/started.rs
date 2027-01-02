// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! [`Started`]: what the start hands to [`Started::run`].

use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use krishiv_platform_api::product_events::EventQueue;
use krishiv_platform_catalog::trash::FolderPurge;
use krishiv_platform_computes::admission::Admission;
use krishiv_platform_computes::router_stream::Relay as RouterRelay;
use krishiv_platform_computes::sizes::SizeList;
use krishiv_platform_computes::statement_api::StatementEngine;
use krishiv_platform_ext::EventSink;
use krishiv_platform_identity::compute_token::SignerSlot as TokenSignerSlot;
use krishiv_platform_identity::verifier::PlatformKeys;
use krishiv_platform_jobs::logs::RunLogs;
use krishiv_platform_mcp::spool::Spool;
use krishiv_platform_records::serve::IngestService;
use krishiv_platform_store::Store;
use krishiv_platform_store::queue::housekeeping::Work;
use tokio::net::{TcpListener, UnixListener};

use super::probe::Ready;
use crate::compute_loop::Computes;
use crate::install_authority::InstallAuthority;
use crate::job_container::SandboxSlot;
use crate::job_loops::JobLoops;
use crate::programs_tls::ProgramsTls;
use crate::root_key::RootKeys;
use crate::sandbox_loop::Setup;
use crate::view_lineage::ViewLineage;
use crate::volume_files::VolumeCopies;
use crate::webhook_sender::Sender;

/// A process past its checks, with both addresses bound.
pub struct Started {
    pub(super) ingest: IngestService,
    pub(crate) store: Store,
    pub(super) ops: TcpListener,
    pub(super) public: TcpListener,
    pub(super) programs: Option<(UnixListener, Router, PathBuf)>,
    /// The listener, its router and the key set its verifier reads (loaded while the listener serves).
    pub(super) compute_internal: Option<(TcpListener, Router)>,
    /// The platform's keys, which the compute-internal verifier and the MCP token check read: loaded while the
    /// process serves.
    pub(super) keys: PlatformKeys,
    /// The program TLS listener, its router (the socket's routes, callers proven by certificate) and its state.
    pub(super) programs_tls: Option<(TcpListener, Router, Arc<ProgramsTls>)>,
    pub(super) ops_router: Router,
    pub(crate) public_router: Router,
    pub(super) ready: Arc<Ready>,
    pub(super) extra_work: Vec<Arc<dyn Work>>,
    /// The worker that copies and clears the volumes' files; `None` without a store for them.
    pub(super) copies: Option<VolumeCopies>,
    pub(super) authority: Option<Arc<InstallAuthority>>,
    /// The root keys of the install's secrets, whose rotations `run` keeps; `None` without a secrets store.
    pub(super) root_keys: Option<Arc<RootKeys>>,
    /// Sends the events to the workspaces' webhooks; `None` without a secrets store.
    pub(super) webhooks: Option<Sender>,
    /// The product events' queue and where `run` writes it; `None` without a place to write.
    pub(super) events: Option<(Arc<EventQueue>, Arc<dyn EventSink>)>,
    pub(super) engine: Arc<dyn StatementEngine>,
    /// The compute loop's settings; `run` starts it only with an authority (checked by [`ServeConfig::from_vars`](super::ServeConfig::from_vars)).
    pub(super) computes: Option<Computes>,
    /// The managed storage root's folder, for the members' catalogs ([`crate::compute_loop::catalog_wiring`]).
    pub(super) storage_folder: Option<PathBuf>,
    /// The MCP's spooled tool calls and the router their delivery goes through.
    pub(super) activity: Option<(Arc<Spool>, Router)>,
    /// Deletes the files of purged tables and volumes; `None` without a store for either.
    pub(super) purge_files: Option<Arc<dyn FolderPurge>>,
    /// Where the compute loop puts the signer for the public listener's compute token route, the MCP clients' token
    /// route and the notebook tickets.
    pub(super) signer: TokenSignerSlot,
    /// The sandbox manager's settings, clock and place for results; `run` starts it only with an authority.
    pub(super) sandbox_manager: Option<Setup>,
    /// Where the started sandbox manager is put, for the job loops.
    pub(super) sandbox_slot: SandboxSlot,
    /// The compute loop's part of `[admission]`.
    pub(super) admission: Admission,
    /// The size list, with the rates: what the compute loop sizes members by.
    pub(super) sizes: SizeList,
    /// The job scheduler's loops; `None` without the compute loop's settings and an authority.
    pub(super) job_loops: Option<JobLoops>,
    /// The loop that finds out what the views read.
    pub(super) view_lineage: ViewLineage,
    /// The loop that sends the alerts' emails.
    pub(super) alert_mails: krishiv_platform_dashboards::alert_mails::AlertMails,
    /// The pipelines whose deploys the sweep finishes.
    pub(super) pipelines: krishiv_platform_pipelines::Pipelines,
    /// The task logs' route, whose open streams end when the copy stops.
    pub(super) run_logs: RunLogs,
    /// The router table's streams, which end when the copy stops.
    pub(super) router_relay: Option<Arc<RouterRelay>>,
    /// The data plane's claims of connection tasks, whose waits end when the copy stops.
    pub(super) external: krishiv_platform_catalog::connections::external::External,
}

impl fmt::Debug for Started {
    // Only the bound addresses are shown: nothing else in it says more, and a field added later with connection
    // options would print their password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Started")
            .field("ops", &self.ops.local_addr().ok())
            .field("public", &self.public.local_addr().ok())
            .field(
                "programs",
                &self
                    .programs
                    .as_ref()
                    .and_then(|(l, _, _)| l.local_addr().ok()),
            )
            .field(
                "compute_internal",
                &self
                    .compute_internal
                    .as_ref()
                    .and_then(|(l, _)| l.local_addr().ok()),
            )
            .field(
                "programs_tls",
                &self
                    .programs_tls
                    .as_ref()
                    .and_then(|(l, _, _)| l.local_addr().ok()),
            )
            .finish_non_exhaustive()
    }
}
