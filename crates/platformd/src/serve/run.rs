// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A started process: its addresses, and the run until shutdown.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use krishiv_platform_api::serve::{serve_tcp, serve_unix};
use krishiv_platform_catalog::branches::expiry::BranchExpiry;
use krishiv_platform_catalog::connections::tasks::TaskExpiry;
use krishiv_platform_catalog::trash::{HARD_KINDS, ROWS_ONLY_KINDS};
use krishiv_platform_computes::compute_api::query_cancels_work;
use krishiv_platform_computes::statement_api::{BudgetStops, EngineReattach};
use krishiv_platform_computes::statements::statements_work;
use krishiv_platform_computes::{router_stream::ChangesRemoval, wake_route};
use krishiv_platform_cost::watch::BudgetWatch;
use krishiv_platform_identity::agent_sweep::{Held, removal_work};
use krishiv_platform_identity::authority::StatementsCertificate;
use krishiv_platform_records::alert_eval::AlertChecks;
use krishiv_platform_records::diagnoses::Diagnoses;
use krishiv_platform_records::digests::AuditDigests;
use krishiv_platform_records::expire::UsageExpire;
use krishiv_platform_records::hours::UsageSplit;
use krishiv_platform_records::late::UsageLate;
use krishiv_platform_records::report_expire::ReportExpire;
use krishiv_platform_store::outbox::relay::{Pass, Relay};
use krishiv_platform_store::queue::housekeeping::{Housekeeping, Work, store_work_holding};
use krishiv_platform_store::records::counters::RecordsCounters;
use krishiv_platform_store::records::{self};
use krishiv_platform_tenancy::purge::{Kinds, WorkspacePurge};
use krishiv_platform_types::clock::{Clock, SystemClock};
use tokio::sync::watch;
use uuid::Uuid;

use super::reports::{log_alert_failure, log_diagnoses_failure, memory_of_size};
use super::sizes::{cost_sizes, size_cores};
use super::{ServeError, Started, log};
use crate::compute_loop::{self, SignerReaders};
use crate::log_text::log_error;
use crate::sandbox_loop;

impl Started {
    /// The ops listener's bound address.
    ///
    /// # Errors
    /// The socket's error.
    pub fn ops_addr(&self) -> io::Result<SocketAddr> {
        self.ops.local_addr()
    }

    /// The public listener's bound address.
    ///
    /// # Errors
    /// The socket's error.
    pub fn public_addr(&self) -> io::Result<SocketAddr> {
        self.public.local_addr()
    }

    /// The compute-internal listener's bound address; `None` when it is not served.
    ///
    /// # Errors
    /// The socket's error.
    pub fn compute_internal_addr(&self) -> io::Result<Option<SocketAddr>> {
        self.compute_internal
            .as_ref()
            .map(|(l, _)| l.local_addr())
            .transpose()
    }

    /// The program TLS listener's bound address; `None` when it is not served.
    ///
    /// # Errors
    /// The socket's error.
    pub fn programs_tls_addr(&self) -> io::Result<Option<SocketAddr>> {
        self.programs_tls
            .as_ref()
            .map(|(l, _, _)| l.local_addr())
            .transpose()
    }

    /// Whether the program-internal socket is bound.
    #[must_use]
    pub const fn serves_programs(&self) -> bool {
        self.programs.is_some()
    }

    /// `platformd`'s statements certificate for the engine calls ([`AUTHORITY_DIR`](super::AUTHORITY_DIR)); `None` without the directory or
    /// before `init`. Read at the first call after `init` when the start found no install, then kept.
    ///
    /// # Errors
    /// As [`InstallAuthority::statements_certificate`](crate::install_authority::InstallAuthority::statements_certificate).
    pub async fn statements_certificate(
        &self,
    ) -> Result<Option<Arc<StatementsCertificate>>, ServeError> {
        match &self.authority {
            Some(authority) => authority.statements_certificate().await,
            None => Ok(None),
        }
    }

    /// Adds a piece of housekeeping work beside the process's own, registered by [`Started::run`].
    #[must_use]
    pub fn with_work(mut self, work: Arc<dyn Work>) -> Self {
        self.extra_work.push(work);
        self
    }

    /// Registers the housekeeping work, then serves both listeners and runs the loop until `shutdown`
    /// completes or a listener ends; `/readyz` is `200` in between. Then the shutdown order of the module
    /// documentation: public drain, then ops, while the loop finishes its pass.
    ///
    /// # Errors
    /// [`ServeError::Store`] when the work cannot be registered (nothing was served then);
    /// [`ServeError::Serve`] when a listener failed or ended before shutdown.
    pub async fn run(self, shutdown: impl Future<Output = ()> + Send) -> Result<(), ServeError> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        // The records work counts into it; the metrics registry (OB-T1) reads it when it lands.
        let counters = Arc::new(RecordsCounters::default());
        let relay = Relay::new(self.store.clone(), Arc::clone(&clock), Uuid::new_v4());
        let mut loop_ = Housekeeping::new(self.store.clone(), clock, Uuid::new_v4());
        // The diagnoses of failed and cancelled queries (OP-1 piece 6), with the size list the computes run at.
        let diagnoses = Diagnoses::new(
            self.store.clone(),
            memory_of_size(self.sizes.clone()),
            Arc::clone(&counters),
            Arc::new(log_diagnoses_failure),
        );
        let alerts = AlertChecks::new(self.store.clone(), Arc::new(log_alert_failure));
        // The file events a Trigger loop has still to read stay in the outbox.
        for work in store_work_holding(vec![
            Arc::new(krishiv_platform_jobs::feed::FeedHold),
            Arc::new(krishiv_platform_pipelines::PipelineFeedHold),
        ])
        .into_iter()
        .chain(records::records_work(&self.store, &counters))
        .chain([Arc::new(diagnoses) as _, Arc::new(alerts) as _])
        .chain(krishiv_platform_api::housekeeping::api_work())
        .chain([
            Arc::new(UsageSplit::new(self.store.clone(), size_cores(&self.sizes))) as _,
            Arc::new(UsageLate::new(self.store.clone(), counters.clone())) as _,
            Arc::new(UsageExpire::default()) as _,
            Arc::new(ReportExpire::default()) as _,
            Arc::new(AuditDigests::new(self.store.clone())) as _,
            Arc::new(BudgetWatch::new(
                self.store.clone(),
                cost_sizes(&self.sizes),
            )) as _,
        ])
        .chain(krishiv_platform_notebooks::housekeeping::notebook_work(
            self.store.clone(),
        ))
        .chain(krishiv_platform_access::expiry::access_work(&self.store))
        .chain(krishiv_platform_catalog::quality::quality_work(&self.store))
        .chain(krishiv_platform_catalog::proposals::expiry::proposal_work(
            &self.store,
        ))
        .chain(krishiv_platform_catalog::maintenance::planner::maintenance_work(&self.store))
        .chain(krishiv_platform_git::housekeeping::git_work(
            self.store.clone(),
        ))
        // The statements' housekeeping asks the members with the statement routes' engine (HQ1-2b).
        .chain(statements_work(Arc::new(EngineReattach::new(
            self.engine.clone(),
            self.store.clone(),
        ))))
        // The queries that a used-up budget stops, with the same engine.
        .chain([Arc::new(BudgetStops::new(self.store.clone(), self.engine)) as _])
        .chain([
            Arc::new(crate::trash::trash_purge(self.purge_files, |held| {
                log("trash_purge_held", held)
            })) as _,
        ])
        .chain(self.authority.as_ref().map(|a| a.renewal_work()))
        .chain(self.root_keys.as_ref().map(|r| r.rotation_work()))
        .chain(removal_work(
            &self.store,
            &(Arc::new(|held: &str| log("agent_removal_held", held)) as Held),
        ))
        .chain([Arc::new(BranchExpiry::new(self.store.clone())) as _])
        .chain([Arc::new(TaskExpiry::new(self.store.clone())) as _])
        .chain([Arc::new(WorkspacePurge::new(
            Kinds {
                rows_only: &ROWS_ONLY_KINDS,
                hard: &HARD_KINDS,
            },
            krishiv_platform_records::hours::KEPT,
            Arc::new(|held| log("workspace_purge_held", held)),
        )) as _])
        .chain([Arc::new(ChangesRemoval) as _])
        .chain(wake_route::wakes_work())
        .chain([query_cancels_work(&self.store)])
        .chain(self.extra_work)
        {
            loop_.register(work)?;
        }
        loop_.start().await?;
        let mut copies = self.copies;
        if let Some(copies) = &copies {
            copies.start().await?;
        }

        // The stage: 0 serving, 1 the public listener drains, 2 the ops listener and the loop stop too.
        let (stage, staged) = watch::channel(0_u8);
        let at = |mut rx: watch::Receiver<u8>, level: u8| async move {
            // An error means the sender is gone, which also means stop.
            let _ = rx.wait_for(|s| *s >= level).await;
        };
        let mut ops = tokio::spawn(serve_tcp(self.ops, self.ops_router, at(staged.clone(), 2)));
        // The platform's key set is loaded beside the public listener, which always runs, and stops with it (the load
        // never ends on its own).
        let mut public = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let (public, router) = (self.public, self.public_router);
            let load = self
                .keys
                .clone()
                .run(self.store.clone(), |e| log("platform_keys", e));
            async move {
                tokio::select! {
                    served = serve_tcp(public, router, stop) => served,
                    never = load => match never {},
                }
            }
        });
        // No socket: a task that waits for the stop and ends cleanly, so the stages stay one shape.
        let mut programs = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let programs = self.programs;
            async move {
                match programs {
                    Some((listener, router, path)) => {
                        // The socket's file is unlinked inside the shutdown future, which axum polls while this
                        // listener is still open: the file is provably this process's then (`bind_unix` refuses a
                        // socket that answers). Not after the drain: axum drops the listener when the stop fires and
                        // only then waits for the open requests, so during the drain the file is a socket nobody
                        // answers, which a second `platformd` may replace with its own. The open connections drain
                        // on their own, without the file.
                        let stop = async move {
                            stop.await;
                            if let Err(e) = std::fs::remove_file(&path)
                                && e.kind() != io::ErrorKind::NotFound
                            {
                                log("programs_socket_left", &format!("{}: {e}", path.display()));
                            }
                        };
                        serve_unix(listener, router, stop).await
                    }
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        // Taken before the listener's task takes the listener.
        let listener_names = self
            .programs_tls
            .as_ref()
            .map(|(_, _, tls)| tls.names().clone())
            .unwrap_or_default();
        // Drains with the public listener; no listener: a task that waits for the stop, as the socket's.
        let mut programs_tls = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let served = self.programs_tls.zip(self.authority.clone());
            let metrics = Arc::clone(&self.ready.metrics);
            async move {
                match served {
                    Some(((listener, router, tls), authority)) => {
                        tls.serve(listener, router, authority, metrics, stop).await
                    }
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        let compute_internal_addr = self
            .compute_internal
            .as_ref()
            .and_then(|(l, _)| l.local_addr().ok());
        // Drains with the public listener; no listener: a task that waits for the stop, as the socket's.
        let mut compute_internal = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let compute_internal = self.compute_internal;
            async move {
                match compute_internal {
                    Some((listener, router)) => serve_tcp(listener, router, stop).await,
                    None => {
                        stop.await;
                        Ok(())
                    }
                }
            }
        });
        // The loop's shutdown is the stage, never the caller's future: a pass has no bound, and the listeners must
        // not wait for it.
        // The volumes' copy worker and the outbox relay share the task, so a panic of any of them ends the process and
        // none stops unseen.
        let mut housekeeping = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let stop_copies = at(staged.clone(), 1);
            let stop_relay = at(staged.clone(), 1);
            let backfills =
                crate::catalog_wiring::backfills(self.store.clone(), at(staged.clone(), 1));
            async move {
                let copying = async {
                    if let Some(copies) = &mut copies {
                        // On the heap: it holds every sweep of the volumes, and a test thread's stack is small.
                        Box::pin(copies.run(stop_copies)).await;
                    }
                };
                let passes = loop_.run(stop, |pass| match pass {
                    Err(e) => log_error("housekeeping_failed", None, &e),
                    Ok(report) => {
                        for (name, e) in &report.failed {
                            log_error("housekeeping_work_failed", Some(name), e);
                        }
                    }
                });
                let relaying = relay.run(stop_relay, |table, pass| match pass {
                    Err(e) => log_error("outbox_relay_failed", Some(table.name()), &e),
                    Ok(Pass::Lost { .. }) => log("outbox_relay_lease_lost", table.name()),
                    Ok(Pass::Standby | Pass::Stamped { .. }) => {}
                });
                tokio::join!(passes, copying, relaying, backfills);
            }
        });
        // The install authority's renewals, asked for by the housekeeping work, stop with it.
        let mut renewals = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let authority = self.authority.clone();
            async move {
                match authority {
                    Some(authority) => authority.keep(stop).await,
                    None => stop.await,
                }
            }
        });
        // The webhooks' sender, which ends what it is sending.
        let mut webhooks = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let sender = self.webhooks;
            async move {
                match sender {
                    Some(sender) => sender.run(stop).await,
                    None => stop.await,
                }
            }
        });
        // The secrets' rotations, asked for and stopped the same way.
        let mut rotations = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let root_keys = self.root_keys.clone();
            async move {
                match root_keys {
                    Some(root_keys) => root_keys.keep(stop).await,
                    None => stop.await,
                }
            }
        });
        // The sandbox manager stops with the compute loop. A sandbox it leaves behind ends with its lease.
        let mut manager = sandbox_loop::spawn(
            self.sandbox_manager,
            self.sandbox_slot.clone(),
            self.authority.clone(),
            self.store.clone(),
            self.signer.clone(),
            Arc::clone(&self.ready.metrics),
            at(staged.clone(), 1),
        );
        let mut kernels = tokio::spawn(crate::notebooks_mount::keep_kernels(
            self.notebooks,
            at(staged.clone(), 1),
        ));
        // Members of this machine reach the listener at its bound (loopback) address.
        let compute_internal_url = compute_internal_addr.map(|addr| format!("http://{addr}"));
        // The compute loop stops with the housekeeping loop, at the first stage (a pass has no bound either).
        let mut computes = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let store = self.store.clone();
            let storage_folder = self.storage_folder;
            let readers = SignerReaders {
                keys: Some(self.keys.clone()),
                slot: self.signer,
            };
            let signer_users = compute_loop::SignerUsers {
                keys: Some(self.keys),
            };
            let admission = self.admission;
            let sizes = self.sizes;
            let ingest = self.ingest;
            let metrics = Arc::clone(&self.ready.metrics);
            let setup = match (self.computes, self.authority.clone()) {
                (Some(computes), Some(authority)) => Some((computes, authority)),
                (Some(_), None) => {
                    log("compute_loop", "not started: no install authority");
                    None
                }
                (None, _) => {
                    log(
                        "compute_loop",
                        "not configured: computes asked to start stay starting",
                    );
                    None
                }
            };
            async move {
                if let Some((computes, authority)) = setup {
                    compute_loop::run(
                        store,
                        authority,
                        computes,
                        compute_internal_url,
                        signer_users,
                        storage_folder,
                        readers,
                        admission,
                        sizes,
                        metrics,
                        ingest,
                        listener_names,
                        stop,
                    )
                    .await;
                } else {
                    stop.await;
                }
            }
        });
        // Stops after the public listener drained, so the last calls are in its last turn.
        let mut activity = tokio::spawn(crate::mcp_mount::deliver_activity(
            self.activity,
            at(staged.clone(), 2),
        ));
        // Stops at the second stage, when the public listener has drained.
        let mut events = tokio::spawn(super::events::write(self.events, at(staged.clone(), 2)));
        // The job loops stop with the compute loop: a run's compute is asked of that one.
        let mut job_loops = tokio::spawn({
            let stop = at(staged.clone(), 1);
            let job_loops = self.job_loops;
            async move {
                match job_loops {
                    Some(job_loops) => job_loops.run(stop).await,
                    None => stop.await,
                }
            }
        });
        let mut view_lineage = tokio::spawn(self.view_lineage.run(at(staged.clone(), 1)));
        let mut pipeline_deploys = tokio::spawn(crate::pipelines_mount::sweep_deploys(
            self.pipelines,
            at(staged.clone(), 1),
        ));
        self.ready.serving.store(true, Ordering::Release);
        log("serving", "ready");

        let mut public_ended = None;
        let mut programs_ended = None;
        let mut programs_tls_ended = None;
        let mut compute_internal_ended = None;
        let mut ops_ended = None;
        let mut loop_ended = None;
        tokio::select! {
            () = shutdown => log("stopping", "shutdown"),
            ended = &mut public => public_ended = Some(ended),
            ended = &mut programs => programs_ended = Some(ended),
            ended = &mut programs_tls => programs_tls_ended = Some(ended),
            ended = &mut compute_internal => compute_internal_ended = Some(ended),
            ended = &mut ops => ops_ended = Some(ended),
            ended = &mut housekeeping => loop_ended = Some(ended),
        }
        let early = if public_ended.is_some() {
            Some("the public listener")
        } else if programs_ended.is_some() {
            Some("the program-internal listener")
        } else if programs_tls_ended.is_some() {
            Some("the program TLS listener")
        } else if compute_internal_ended.is_some() {
            Some("the compute-internal listener")
        } else if ops_ended.is_some() {
            Some("the ops listener")
        } else if loop_ended.is_some() {
            Some("the housekeeping loop")
        } else {
            None
        };
        if let Some(what) = early {
            log("stopping", &format!("{what} ended before shutdown"));
        }
        self.ready.serving.store(false, Ordering::Release);
        // A send fails only when every receiver is gone: nothing is left to stop then.
        let _ = stage.send(1);
        // The drain waits for every open answer, and a followed log stays open for up to an hour.
        self.run_logs.stop();
        // As is the router's table stream.
        if let Some(relay) = &self.router_relay {
            relay.close();
        }
        // And a claim that waits for a connection's task.
        self.external.close();
        log("stopping", "draining the public listener");
        let public_ended = match public_ended {
            Some(ended) => ended,
            None => public.await,
        };
        let programs_ended = match programs_ended {
            Some(ended) => ended,
            None => programs.await,
        };
        let programs_tls_ended = match programs_tls_ended {
            Some(ended) => ended,
            None => programs_tls.await,
        };
        let compute_internal_ended = match compute_internal_ended {
            Some(ended) => ended,
            None => compute_internal.await,
        };
        let _ = stage.send(2);
        log("stopping", "draining the ops listener");
        let ops_ended = match ops_ended {
            Some(ended) => ended,
            None => ops.await,
        };
        let loop_ended = match loop_ended {
            Some(ended) => ended,
            None => housekeeping.await,
        };
        // The compute loop is not one of the early ends: without settings it only waits for the stage.
        if let Err(e) = (&mut computes).await {
            log("compute_loop_failed", &e.to_string());
        }
        if let Err(e) = (&mut activity).await {
            log("mcp_activity_failed", &e.to_string());
        }
        if let Err(e) = (&mut manager).await {
            log("sandbox_manager_failed", &e.to_string());
        }
        if let Err(e) = (&mut kernels).await {
            log("notebook_kernels_failed", &e.to_string());
        }
        if let Err(e) = (&mut job_loops).await {
            log("job_loops_failed", &e.to_string());
        }
        if let Err(e) = (&mut view_lineage).await {
            log("view_lineage_ended", &e.to_string());
        }
        if let Err(e) = (&mut pipeline_deploys).await {
            log("pipeline_deploys_ended", &e.to_string());
        }
        if let Err(e) = (&mut renewals).await {
            log("install_authority_renewal_failed", &e.to_string());
        }
        if let Err(e) = (&mut rotations).await {
            log("secret_rotations_ended", &e.to_string());
        }
        if let Err(e) = (&mut webhooks).await {
            log("webhook_sender_ended", &e.to_string());
        }
        if let Err(e) = (&mut events).await {
            log("product_events_failed", &e.to_string());
        }

        // The first real error, else the early end itself.
        let mut failed = None;
        for ended in [
            public_ended,
            programs_ended,
            programs_tls_ended,
            compute_internal_ended,
            ops_ended,
        ] {
            match ended {
                Ok(Ok(())) => {}
                Ok(Err(e)) => failed = failed.or(Some(e)),
                Err(e) => failed = failed.or(Some(io::Error::other(e))),
            }
        }
        if let Err(e) = loop_ended {
            failed = failed.or(Some(io::Error::other(e)));
        }
        let failed = failed.or_else(|| {
            early.map(|what| io::Error::other(format!("{what} ended before shutdown")))
        });
        failed.map_or(Ok(()), |e| Err(ServeError::Serve(e)))
    }
}
