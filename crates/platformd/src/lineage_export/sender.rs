// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The loop that sends finished runs to the workspaces' receivers.
//!
//! Every copy of `platformd` runs it: a workspace belongs to the copy that claimed it until the claim ends, and a
//! receiver that fails pauses its own workspace only. A run is sent again when a copy stops between the answer and the
//! note of it; it has the same `runId` then, so a receiver keeps one run.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use http::header::{CONTENT_TYPE, HeaderName, HeaderValue};
use http::{HeaderMap, Method, Uri};
use krishiv_platform_outbound::{Client, Egress, Limits, OutboundError, Request, Rules, webhook};
use krishiv_platform_records::openlineage::{Run, run_events};
use krishiv_platform_store::{Store, StoreError};
use serde_json::Value;
use tokio::task::JoinSet;
use tokio::time::Instant;
use uuid::Uuid;

use super::resolve::{self, Found};
use super::sealer::{HeaderOf, HeaderSealer};
use super::store::{self, Moved, Setting};
use crate::log_text::log_error;
use crate::serve::log;

/// The pause between two looks when nothing was sent.
const POLL: Duration = Duration::from_secs(5);
/// The most workspaces of one look.
const AT_A_LOOK: i64 = 64;
/// The most workspaces that are sent at a time.
const CONCURRENT: usize = 8;
/// The longest that one workspace is sent before the next has its turn.
const TURN: Duration = Duration::from_secs(10);
/// How long a claim lasts without progress: longer than both requests of a run.
const LEASE: Duration = Duration::from_mins(1);

/// Why a receiver did not take an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Problem {
    /// It answered that this event is not one it takes: sending it again changes nothing.
    Refused(String),
    /// It may take the event later, or once the setting is corrected.
    Again(String),
}

impl Problem {
    /// The word for the setting's status: never text of the receiver.
    pub(crate) fn word(&self) -> &str {
        match self {
            Self::Refused(word) | Self::Again(word) => word,
        }
    }
}

/// Sends one event, under the install's egress policy.
#[derive(Debug, Clone)]
pub(crate) struct Poster {
    https: Client,
    /// For the hosts in `plain` only.
    http: Client,
    plain: Vec<String>,
}

/// Where a workspace's events go.
pub(crate) struct Receiver {
    url: String,
    header: Option<(HeaderName, HeaderValue)>,
}

impl Poster {
    /// Over the system's resolver and network.
    pub(crate) fn new(egress: &Egress) -> Result<Self, OutboundError> {
        Self::with(egress, |rules| Client::new(rules, Limits::default()))
    }

    /// Over the clients that `client` makes. `http` is for the hosts that the policy names, as for webhooks.
    pub(crate) fn with(
        egress: &Egress,
        client: impl Fn(Rules) -> Result<Client, OutboundError>,
    ) -> Result<Self, OutboundError> {
        let rules = |allow_http| Rules {
            egress: egress.clone(),
            allow_http,
        };
        Ok(Self {
            https: client(rules(false))?,
            http: client(rules(true))?,
            plain: egress.allow_private_hosts.clone(),
        })
    }

    fn client(&self, url: &str) -> &Client {
        let named = url.starts_with("http://")
            && url
                .parse::<Uri>()
                .ok()
                .and_then(|url| url.host().map(str::to_owned))
                .is_some_and(|host| {
                    self.plain
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&host))
                });
        if named { &self.http } else { &self.https }
    }

    /// Posts `event`; any `2xx` is a yes.
    pub(crate) async fn post(&self, to: &Receiver, event: &Value) -> Result<(), Problem> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some((name, value)) = &to.header {
            headers.insert(name.clone(), value.clone());
        }
        let request = Request {
            method: Method::POST,
            url: to.url.clone(),
            headers,
            body: event.to_string().into(),
        };
        let status = self
            .client(&to.url)
            .send_for_status(&request)
            .await
            .map_err(|e| Problem::Again(unanswered(&e).to_owned()))?;
        if status.is_success() {
            return Ok(());
        }
        let word = format!("status_{}", status.as_u16());
        Err(match status.as_u16() {
            400 | 413 | 422 => Problem::Refused(word),
            _ => Problem::Again(word),
        })
    }
}

/// The word for a request without an answer. The error itself can quote the address, so it is not kept.
fn unanswered(error: &OutboundError) -> &'static str {
    match error {
        OutboundError::BadUrl(_) => "bad_address",
        OutboundError::Unresolved { .. } => "host_not_found",
        OutboundError::Refused { .. } => "address_refused",
        OutboundError::Connect(_) => "no_connection",
        OutboundError::Tls(_) => "tls_failed",
        OutboundError::Deadline(_) => "no_answer_in_time",
        OutboundError::Http(_) | OutboundError::TooLarge(_) => "bad_answer",
    }
}

/// The receiver of a setting, with its header's value opened.
pub(crate) async fn receiver(
    sealer: &HeaderSealer,
    org: Uuid,
    ws: Uuid,
    setting: &Setting,
) -> Result<Receiver, Problem> {
    let url = setting
        .url
        .clone()
        .ok_or_else(|| Problem::Again("bad_address".to_owned()))?;
    let header = match (&setting.header_name, &setting.header_value) {
        (Some(name), Some(sealed)) => {
            let closed = || Problem::Again("header_not_opened".to_owned());
            let of = HeaderOf {
                org_id: org,
                workspace_id: ws,
                origin: super::origin(&url),
                name,
            };
            let value = sealer.open(of, sealed).await.map_err(|_| closed())?;
            let mut value = HeaderValue::from_bytes(&value).map_err(|_| closed())?;
            value.set_sensitive(true);
            let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| closed())?;
            Some((name, value))
        }
        _ => None,
    };
    Ok(Receiver { url, header })
}

/// The loop.
#[derive(Debug, Clone)]
pub(crate) struct LineageSender {
    store: Store,
    poster: Poster,
    sealer: HeaderSealer,
    /// The public address of the Iceberg catalog, which names the tables.
    catalog_uri: Arc<str>,
}

impl LineageSender {
    /// Over `store`; `console_url` is the public address of this server.
    pub(crate) fn new(
        store: Store,
        poster: Poster,
        sealer: HeaderSealer,
        console_url: &str,
    ) -> Self {
        let root = krishiv_platform_catalog::iceberg::routes::ROOT;
        Self {
            store,
            poster,
            sealer,
            catalog_uri: format!("{}{root}", console_url.trim_end_matches('/')).into(),
        }
    }

    /// Runs until `stop` ends. A run that is being sent then is sent again by the next copy, as the same run.
    pub(crate) async fn run(self, stop: impl Future<Output = ()> + Send) {
        tokio::pin!(stop);
        let work = async {
            loop {
                let more = match self.pass().await {
                    Ok(more) => more,
                    Err(e) => {
                        log_error("lineage_export_failed", None, &e);
                        false
                    }
                };
                if !more {
                    tokio::time::sleep(POLL).await;
                }
            }
        };
        log("lineage_export", "running");
        tokio::select! {
            () = work => {}
            () = &mut stop => {}
        }
    }

    /// One look: every workspace that is due has a turn. Answers whether anything moved.
    pub(crate) async fn pass(&self) -> Result<bool, StoreError> {
        let mut due: VecDeque<_> = store::due(&self.store, AT_A_LOOK).await?.into();
        let mut turns = JoinSet::new();
        let mut moved = false;
        loop {
            while turns.len() < CONCURRENT
                && let Some((org, ws)) = due.pop_front()
            {
                let sender = self.clone();
                turns.spawn(async move { sender.turn(org, ws).await });
            }
            match turns.join_next().await {
                None => return Ok(moved),
                Some(Ok(Ok(more))) => moved |= more,
                // The workspace's claim ends by itself; the others go on.
                Some(Ok(Err(e))) => log_error("lineage_export_turn_failed", None, &e),
                Some(Err(e)) => log_error("lineage_export_turn_ended", None, &e),
            }
        }
    }

    async fn turn(&self, org: Uuid, ws: Uuid) -> Result<bool, StoreError> {
        let claim = Uuid::new_v4();
        let mut tx = self.store.workspace(org, ws).await?;
        let taken = store::claim(&mut tx, org, ws, claim, LEASE).await?;
        if taken.is_some() {
            store::give_up_old(&mut tx, org, ws, claim).await?;
        }
        let setting = match taken {
            Some(_) => store::read(&mut tx, org, ws).await?,
            None => None,
        };
        tx.commit().await?;
        let Some(setting) = setting else {
            return Ok(false);
        };
        let mut moved = false;
        let ended = match receiver(&self.sealer, org, ws, &setting).await {
            Ok(to) => self.send(org, ws, claim, &setting, &to, &mut moved).await?,
            Err(problem) => Err(problem),
        };
        let mut tx = self.store.workspace(org, ws).await?;
        match ended {
            Ok(()) => store::release(&mut tx, claim).await?,
            Err(problem) => {
                // The setting as it is now: a run that went through began the count again.
                let now = store::read(&mut tx, org, ws).await?;
                let failures = now
                    .map_or(0, |s| s.attempts.unsigned_abs())
                    .saturating_add(1);
                // The pauses are the webhooks'; they do not end, as the export is never switched off by a failure.
                let pause = webhook::retry_after(failures, Duration::ZERO)
                    .unwrap_or(Duration::from_hours(1));
                store::failed(&mut tx, claim, problem.word(), pause).await?;
            }
        }
        tx.commit().await?;
        Ok(moved)
    }

    /// Sends runs until none wait, the turn's time is over, or the receiver fails.
    async fn send(
        &self,
        org: Uuid,
        ws: Uuid,
        claim: Uuid,
        setting: &Setting,
        to: &Receiver,
        moved: &mut bool,
    ) -> Result<Result<(), Problem>, StoreError> {
        let until = Instant::now() + TURN;
        let mut position = setting.position;
        loop {
            let mut tx = self.store.workspace(org, ws).await?;
            let runs = store::next_runs(&mut tx, org, ws, position).await?;
            tx.rollback().await?;
            if runs.is_empty() {
                return Ok(Ok(()));
            }
            for run in runs {
                if Instant::now() >= until {
                    return Ok(Ok(()));
                }
                let mut tx = self.store.workspace(org, ws).await?;
                let found =
                    resolve::load(&mut tx, (org, ws), setting, &self.catalog_uri, &run).await?;
                tx.rollback().await?;
                let answer = match found {
                    Found::Run(run) => Some(self.events(to, &run).await),
                    Found::Nothing | Found::Later => None,
                };
                let what = match &answer {
                    None => Moved::Passed,
                    Some(Ok(())) => Moved::Sent,
                    Some(Err(Problem::Refused(word))) => Moved::Refused(word),
                    Some(Err(again)) => return Ok(Err(again.clone())),
                };
                let mut tx = self.store.workspace(org, ws).await?;
                let held = store::moved(&mut tx, claim, run.last, what, LEASE).await?;
                tx.commit().await?;
                if !held {
                    return Ok(Ok(()));
                }
                *moved = true;
                position = run.last;
            }
        }
    }

    /// Both events of a run, the end only after the start was taken.
    async fn events(&self, to: &Receiver, run: &Run) -> Result<(), Problem> {
        for event in run_events(run) {
            self.poster.post(to, &event).await?;
        }
        Ok(())
    }
}
