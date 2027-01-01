// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The routes of `platformd` from which the role takes its tasks, over the program Unix socket. Each call is a
//! connection of its own. No body is logged: one of them holds a password.

use std::path::PathBuf;
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use krishiv_platform_external_postgres::Zeroizing;
use krishiv_platform_types::OperationId;
use krishiv_platform_types::log::Cause;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::net::UnixStream;
use tokio::time::timeout;
use uuid::Uuid;

use super::listing::{self, Listed};

/// `platformd` lets a claim wait for 25 seconds and ends it after 35.
const CLAIM_TIMEOUT: Duration = Duration::from_secs(40);

/// The bound on one try of a report.
const FINISH_TIMEOUT: Duration = Duration::from_secs(5);

/// The bytes an answer may have. The largest holds the text of certificate authorities, 64 KiB before JSON's escapes,
/// and the names of the namespaces to be listed.
const MAX_ANSWER: usize = 8 * 1024 * 1024;

/// Why a call gave nothing.
#[derive(Debug)]
pub(super) enum Failure {
    /// `platformd` answered with this status.
    Refused(StatusCode),
    /// It gave no answer, or none that is understood.
    Lost(Cause),
}

impl Failure {
    /// Whether asking again gives the same answer.
    pub(super) fn is_final(&self) -> bool {
        matches!(self, Self::Refused(status) if !status.is_server_error())
    }

    pub(super) fn cause(&self) -> Cause {
        match self {
            // What the administrator has to know, for the logs are where they look.
            Self::Refused(StatusCode::CONFLICT) => {
                Cause::new("status 409: the install has more than one organization")
            }
            Self::Refused(status) if matches!(status.as_u16(), 401 | 403) => Cause::new("status ")
                .number(status.as_u16().into())
                .words(": this process's user id is not KRISHIV_PROGRAMS_EXTERNAL_UID"),
            Self::Refused(status) => Cause::new("status ").number(status.as_u16().into()),
            Self::Lost(cause) => cause.clone(),
        }
    }
}

/// A claimed task.
#[derive(Debug, Deserialize)]
pub(super) struct Task {
    /// For a test, the id of its operation. A listing has no operation.
    #[serde(rename = "task")]
    pub(super) id: OperationId,
    pub(super) kind: String,
    /// The kind of the connection. A `platformd` that does not tell it knows databases only.
    #[serde(default = "postgres")]
    pub(super) connector: String,
    pub(super) expires_in_seconds: u64,
}

/// The connector of a database.
pub(super) const POSTGRES: &str = "postgres";

/// The connector of an outside Iceberg catalog.
pub(super) const ICEBERG_REST: &str = "iceberg_rest";

fn postgres() -> String {
    POSTGRES.to_owned()
}

/// Where a task connects, by its connector.
pub(super) enum Resolved {
    Database(Target),
    Catalog(CatalogTarget),
}

impl Resolved {
    pub(super) fn expires_in_seconds(&self) -> f64 {
        match self {
            Self::Database(target) => target.expires_in_seconds,
            Self::Catalog(target) => target.expires_in_seconds,
        }
    }
}

/// An outside Iceberg catalog, and what signs in to it. It has no `Debug`, so nothing prints it.
#[derive(Deserialize)]
pub(super) struct CatalogTarget {
    /// The address before `/v1`, without a `/` at its end.
    pub(super) uri: String,
    #[serde(default)]
    pub(super) warehouse: Option<String>,
    /// `bearer` or `oauth2_client_credentials`.
    pub(super) auth: String,
    #[serde(default)]
    pub(super) client_id: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
    /// The server that gives the token, when it is not the catalog itself.
    #[serde(default)]
    pub(super) token_uri: Option<String>,
    /// The token, or the client's secret.
    #[serde(deserialize_with = "zeroized")]
    pub(super) credential: Zeroizing<String>,
    #[serde(default)]
    pub(super) tls_ca: Option<String>,
    /// As of a database: required.
    pub(super) refuse: Vec<String>,
    /// The only namespaces to be listed. `None`: all.
    #[serde(default)]
    pub(super) schemas: Option<Vec<String>>,
    /// The table to be read, for a task of that kind.
    #[serde(default)]
    pub(super) table: Option<TableName>,
    pub(super) expires_in_seconds: f64,
}

/// One table or view of an outside catalog. A name of a customer, so it has no `Debug`.
#[derive(Deserialize)]
pub(super) struct TableName {
    pub(super) schema: String,
    pub(super) name: String,
    pub(super) view: bool,
}

/// Where a task connects, and with what. It has no `Debug`, so nothing prints it.
#[derive(Deserialize)]
pub(super) struct Target {
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) database: String,
    pub(super) user: String,
    #[serde(deserialize_with = "zeroized")]
    pub(super) password: Zeroizing<String>,
    pub(super) tls: String,
    #[serde(default)]
    pub(super) tls_ca: Option<String>,
    /// The platform's own addresses. Required: without them nothing is connected to.
    pub(super) refuse: Vec<String>,
    /// The most that the connection, and the catalog that reads through it, allow one statement.
    pub(super) statement_timeout_seconds: u64,
    pub(super) expires_in_seconds: f64,
}

pub(super) fn zeroized<'de, D: Deserializer<'de>>(from: D) -> Result<Zeroizing<String>, D::Error> {
    String::deserialize(from).map(Zeroizing::new)
}

/// One check of a report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Check {
    pub(super) name: &'static str,
    pub(super) result: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) sqlstate: Option<String>,
}

#[derive(Serialize)]
struct Instance<'a> {
    instance: &'a str,
}

#[derive(Serialize)]
struct Report<'a> {
    instance: &'a str,
    checks: &'a [Check],
}

/// The end of a task, as it is sent, so that each try sends the same.
pub(super) struct Told {
    /// What the route's path ends with.
    verb: &'static str,
    body: Bytes,
}

/// `platformd`, as this instance of the role asks it.
pub(super) struct Platformd {
    socket: PathBuf,
    instance: String,
}

impl Platformd {
    /// Draws the instance's id, which tells two copies of the role apart and gives no right.
    pub(super) fn new(socket: PathBuf) -> Self {
        Self {
            socket,
            instance: Uuid::new_v4().simple().to_string(),
        }
    }

    /// Waits for a task, as long as `platformd` lets it. `None`: there was none.
    pub(super) async fn claim(&self) -> Result<Option<Task>, Failure> {
        let (status, body) = self
            .ask(
                "/internal/v1/external/tasks:claim",
                &self.me(),
                CLAIM_TIMEOUT,
            )
            .await?;
        match status {
            StatusCode::NO_CONTENT => Ok(None),
            StatusCode::OK => read(&body).map(Some),
            refused => Err(Failure::Refused(refused)),
        }
    }

    /// The address and the password of a claimed task. It is never asked again: the answer is given once.
    pub(super) async fn resolve(&self, task: &Task) -> Result<Resolved, Failure> {
        let path = format!("/internal/v1/external/tasks/{}:resolve", task.id);
        // The caller ends this at the task's deadline.
        let (status, body) = self.ask(&path, &self.me(), CLAIM_TIMEOUT).await?;
        if status != StatusCode::OK {
            return Err(Failure::Refused(status));
        }
        if task.connector == ICEBERG_REST {
            read(&body).map(Resolved::Catalog)
        } else {
            read(&body).map(Resolved::Database)
        }
    }

    /// What a test found, to be sent.
    pub(super) fn tested(&self, checks: &[Check]) -> Result<Told, Failure> {
        let report = Report {
            instance: &self.instance,
            checks,
        };
        Ok(Told {
            verb: "finish",
            body: json(&report)?,
        })
    }

    /// What a listing read, to be sent.
    pub(super) fn listed(&self, listed: &Listed) -> Result<Told, Failure> {
        Ok(Told {
            verb: "listing",
            body: listing::body(&self.instance, listed).map_err(|_| unwritten())?,
        })
    }

    /// Ends a claimed task.
    pub(super) async fn finish(&self, task: &Task, told: &Told) -> Result<(), Failure> {
        let path = format!("/internal/v1/external/tasks/{}:{}", task.id, told.verb);
        match self.send(&path, told.body.clone(), FINISH_TIMEOUT).await?.0 {
            StatusCode::NO_CONTENT => Ok(()),
            refused => Err(Failure::Refused(refused)),
        }
    }

    fn me(&self) -> Instance<'_> {
        Instance {
            instance: &self.instance,
        }
    }

    async fn ask(
        &self,
        path: &str,
        body: &impl Serialize,
        limit: Duration,
    ) -> Result<(StatusCode, Bytes), Failure> {
        self.send(path, json(body)?, limit).await
    }

    async fn send(
        &self,
        path: &str,
        body: Bytes,
        limit: Duration,
    ) -> Result<(StatusCode, Bytes), Failure> {
        timeout(limit, self.exchange(path, body))
            .await
            .unwrap_or_else(|_| Err(Cause::new("no answer in time")))
            .map_err(Failure::Lost)
    }

    async fn exchange(&self, path: &str, body: Bytes) -> Result<(StatusCode, Bytes), Cause> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| Cause::new("connect: ").io_kind(e.kind()))?;
        let (mut sender, driver) =
            hyper::client::conn::http1::handshake::<_, Full<Bytes>>(TokioIo::new(stream))
                .await
                .map_err(|_| Cause::new("handshake"))?;
        let exchange = async {
            let request = Request::post(path)
                .header(header::HOST, "platformd")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Full::new(body))
                .map_err(|_| Cause::new("request"))?;
            let answer = sender
                .send_request(request)
                .await
                .map_err(|_| Cause::new("no answer"))?;
            let status = answer.status();
            let body = Limited::new(answer.into_body(), MAX_ANSWER)
                .collect()
                .await
                .map_err(|_| Cause::new("the body ended early or is too large"))?;
            Ok((status, body.to_bytes()))
        };
        // Both in this task: when the call is given up, nothing of the connection stays behind.
        let mut exchange = std::pin::pin!(exchange);
        tokio::select! {
            answer = &mut exchange => answer,
            // The connection can end just before its last bytes are read here.
            _ = driver => exchange.await,
        }
    }
}

fn unwritten() -> Failure {
    Failure::Lost(Cause::new("request"))
}

fn json(body: &impl Serialize) -> Result<Bytes, Failure> {
    serde_json::to_vec(body)
        .map(Bytes::from)
        .map_err(|_| unwritten())
}

/// Parses an answer. The parser's own message is dropped: it may repeat a value.
fn read<T: serde::de::DeserializeOwned>(body: &Bytes) -> Result<T, Failure> {
    serde_json::from_slice(body)
        .map_err(|_| Failure::Lost(Cause::new("the answer is not understood")))
}
