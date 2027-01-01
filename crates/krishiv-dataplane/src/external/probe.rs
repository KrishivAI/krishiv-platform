// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! One test of a connection: the address, the TLS handshake, the sign-in, the database and what the user may do there.
//! A listing opens its session here too, by the same rules.

use std::net::IpAddr;
use std::time::Duration;

use krishiv_platform_external_postgres::{
    Client, ConnectError, Driver, Egress, Login, Reason, Roots, ServerTls, Transport, Verify,
    Zeroizing, connect, pg_check,
};
use krishiv_platform_outbound::{Cidr, own};
use krishiv_platform_types::log::Cause;

use super::platformd::{Check, Target};

/// The bound on resolving the name, on each address, and on the handshake with the sign-in.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The server's own bound on each statement. It is shorter than the time after a task's deadline in which its place
/// stays taken, so nothing of a test runs on beside the next one.
const STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the goodbye to the server may take.
const GOODBYE: Duration = Duration::from_secs(1);

/// The longest message a server may send. The answers of a test are a few words each.
const MAX_MESSAGE: usize = 1024 * 1024;

/// What the customer's server shows for the session, of a listing too.
const APPLICATION: &str = "krishiv-connection-test";

/// The checks, in the order in which they are made and told.
const NAMES: &[&str] = &[REACH, TLS, LOGIN, DATABASE, READ_TABLES, CDC_SETUP];
pub(super) const REACH: &str = "reach";
pub(super) const TLS: &str = "tls";
pub(super) const LOGIN: &str = "login";
const DATABASE: &str = "database";
const READ_TABLES: &str = "read_tables";
const CDC_SETUP: &str = "cdc_setup";

/// The connection's `tls_ca` cannot be used, or `verify-ca` has none.
pub(super) const CA_UNUSABLE: &str = "ca_unusable";

/// Which addresses this process refuses on top of the fixed list and of those that come with a task.
#[derive(Debug)]
pub(super) struct Rules {
    deny: Vec<Cidr>,
    allow_host: bool,
    /// Only in tests: a server may be at this machine's loopback address.
    allow_loopback: bool,
}

impl Rules {
    pub(super) const fn new(deny: Vec<Cidr>, allow_host: bool) -> Self {
        Self {
            deny,
            allow_host,
            allow_loopback: false,
        }
    }

    #[cfg(test)]
    pub(super) const fn with_loopback(mut self) -> Self {
        self.allow_loopback = true;
        self
    }

    /// The rule for one test. This machine's addresses are read each time, for they can change.
    fn egress(&self, platform: &[String]) -> Result<Egress, Cause> {
        let mut deny = self.deny.clone();
        for address in platform {
            let address: IpAddr = address
                .parse()
                .map_err(|_| Cause::new("platformd sent an address that is none"))?;
            deny.push(address.into());
        }
        if !self.allow_host {
            let unread = |e: std::io::Error| {
                Cause::new("this machine's addresses cannot be read: ").io_kind(e.kind())
            };
            deny.extend(own::interfaces().map_err(unread)?);
            deny.extend(own::gateways().map_err(unread)?);
        }
        Ok(Egress {
            deny,
            allow_loopback: self.allow_loopback,
        })
    }

    /// As [`Self::egress`]. `None`: the addresses could not be judged, and `found` has the refusal.
    pub(super) fn egress_or_refuse(
        &self,
        platform: &[String],
        found: &mut Found,
    ) -> Option<Egress> {
        match self.egress(platform) {
            Ok(egress) => Some(egress),
            Err(cause) => {
                tracing::error!(cause = %cause, "a task was refused, for its address could not be judged");
                found.fail(REACH, &Reason::EgressRefused);
                None
            }
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum Outcome {
    #[default]
    NotRun,
    Passed,
    Failed(&'static str, Option<String>),
}

/// What a test has found so far.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Found {
    names: &'static [&'static str],
    /// One for each of `names`.
    outcomes: Vec<Outcome>,
}

/// Nothing yet, of a database.
impl Default for Found {
    fn default() -> Self {
        Self::of(NAMES)
    }
}

impl Found {
    /// Nothing yet, of a connection whose checks are `names`.
    pub(super) fn of(names: &'static [&'static str]) -> Self {
        Self {
            names,
            outcomes: vec![Outcome::NotRun; names.len()],
        }
    }

    fn set(&mut self, check: &str, outcome: Outcome) {
        for (name, slot) in self.names.iter().zip(&mut self.outcomes) {
            if *name == check {
                *slot = outcome;
                return;
            }
        }
    }

    pub(super) fn pass(&mut self, check: &str) {
        self.set(check, Outcome::Passed);
    }

    pub(super) fn fail(&mut self, check: &str, reason: &Reason) {
        let state = reason.sqlstate().map(str::to_owned);
        self.set(check, Outcome::Failed(reason.word(), state));
    }

    pub(super) fn fail_as(&mut self, check: &str, word: &'static str) {
        self.set(check, Outcome::Failed(word, None));
    }

    /// The user's statements failed.
    pub(super) fn fail_reading(&mut self, reason: &Reason) {
        self.fail(READ_TABLES, reason);
    }

    /// The word and the SQLSTATE of the first check that failed.
    pub(super) fn failure(&self) -> Option<(&'static str, Option<String>)> {
        self.outcomes.iter().find_map(|outcome| match outcome {
            Outcome::Failed(word, state) => Some((*word, state.clone())),
            Outcome::NotRun | Outcome::Passed => None,
        })
    }

    /// The time was up: the first check without an answer did not get it in time.
    pub(super) fn out_of_time(&mut self) {
        if let Some(slot) = self.outcomes.iter_mut().find(|o| **o == Outcome::NotRun) {
            *slot = Outcome::Failed(Reason::TcpTimeout.word(), None);
        }
    }

    /// The report for `platformd`.
    pub(super) fn report(&self) -> Vec<Check> {
        self.names
            .iter()
            .zip(&self.outcomes)
            .map(|(&name, outcome)| {
                let (result, reason, sqlstate) = match outcome {
                    Outcome::NotRun => ("not_run", None, None),
                    Outcome::Passed => ("passed", None, None),
                    Outcome::Failed(word, state) => ("failed", Some(*word), state.clone()),
                };
                Check {
                    name,
                    result,
                    reason,
                    sqlstate,
                }
            })
            .collect()
    }

    /// One line for the log: the task, and each failed check with our word and the SQLSTATE.
    pub(super) fn log(&self, task: &str) {
        let mut cause = Cause::new("task ").plain(task);
        for (name, outcome) in self.names.iter().copied().zip(&self.outcomes) {
            if let Outcome::Failed(word, state) = outcome {
                cause = cause.words(", ").words(name).words(": ").words(*word);
                if state.is_some() {
                    cause = cause.words(" ").sqlstate(state.as_deref());
                }
            }
        }
        tracing::info!(cause = %cause, "a connection was tested");
    }
}

/// Tests the connection, and writes each answer into `found` as soon as it is known: the caller may end this at any
/// moment, which closes the session.
pub(super) async fn test(target: &Target, rules: &Rules, found: &mut Found) {
    let Some((client, mut session)) = open(target, rules, found).await else {
        return;
    };
    let statements = pg_check::check(&client, STATEMENT_TIMEOUT);
    let (over, checked) = during(&mut session, statements).await;
    match checked {
        Ok(check) => judge(&check.facts, found),
        Err(reason) => found.fail_reading(&reason),
    }
    goodbye(client, session, over).await;
}

/// Signs in to the database, and writes the checks up to [`DATABASE`] into `found`. `None`: one of them failed.
pub(super) async fn open(
    target: &Target,
    rules: &Rules,
    found: &mut Found,
) -> Option<(Client, Driver)> {
    // What is wrong with the settings is known before anything is connected to.
    let transport = match settings(target) {
        Ok(tls) => Transport::Tls(tls),
        Err((check, word)) => {
            found.fail_as(check, word);
            return None;
        }
    };
    let egress = rules.egress_or_refuse(&target.refuse, found)?;
    let socket = match egress
        .reach(&target.host, target.port, CONNECT_TIMEOUT)
        .await
    {
        Ok(socket) => socket,
        Err(reason) => {
            found.fail(REACH, &reason);
            return None;
        }
    };
    found.pass(REACH);

    let login = Login {
        user: target.user.clone(),
        password: Zeroizing::new(target.password.as_str().to_owned()),
        database: target.database.clone(),
        application_name: APPLICATION.to_owned(),
    };
    let connected = connect(socket, transport, &login, MAX_MESSAGE, CONNECT_TIMEOUT).await;
    drop(login);
    match connected {
        Ok(connected) => {
            for name in [TLS, LOGIN, DATABASE] {
                found.pass(name);
            }
            Some(connected)
        }
        Err(error) => {
            let failed = ended_at(&error);
            for name in NAMES.iter().skip(1).take_while(|name| **name != failed) {
                found.pass(name);
            }
            found.fail(failed, &Reason::of(&error));
            None
        }
    }
}

/// Runs `statements` while `session` carries them. Whether the session is over comes with what they gave.
pub(super) async fn during<T>(
    session: &mut Driver,
    statements: impl Future<Output = Result<T, Reason>>,
) -> (bool, Result<T, Reason>) {
    let mut statements = std::pin::pin!(statements);
    tokio::select! {
        // First, for the end of the session says more than the statement that it broke off.
        biased;
        ended = &mut *session => match ended {
            Err(error) => (true, Err(Reason::of(&error))),
            // The last answer may have come with the end.
            Ok(()) => (true, statements.await),
        },
        given = &mut statements => (false, given),
    }
}

/// Says goodbye, so the server ends the session now.
pub(super) async fn goodbye(client: Client, session: Driver, over: bool) {
    drop(client);
    if !over {
        let _ = tokio::time::timeout(GOODBYE, session).await;
    }
}

/// What is trusted for the connection's TLS.
fn settings(target: &Target) -> Result<ServerTls, (&'static str, &'static str)> {
    // A host that TLS has no name for is one that no lookup finds either.
    ServerTls::new(&target.host, Roots::Public, Verify::Full)
        .map_err(|_| (REACH, Reason::DnsFailed.word()))?;
    let roots = target
        .tls_ca
        .as_ref()
        .map_or(Roots::Public, |pem| Roots::Pem(pem.as_bytes()));
    let verify = match target.tls.as_str() {
        "verify-full" => Verify::Full,
        "verify-ca" => Verify::Authority,
        _ => return Err((TLS, Reason::TlsFailed.word())),
    };
    ServerTls::new(&target.host, roots, verify).map_err(|_| (TLS, CA_UNUSABLE))
}

/// The check at which a connection ended. Those before it passed.
fn ended_at(error: &ConnectError) -> &'static str {
    match error {
        ConnectError::NotLoopback => REACH,
        // A server that says nothing more, or goes, has not shown that the handshake was over.
        ConnectError::TlsNotOffered
        | ConnectError::TlsName
        | ConnectError::Tls
        | ConnectError::Timeout
        | ConnectError::Lost => TLS,
        // The server looks at the database after the password.
        ConnectError::Server(refusal) if matches!(refusal.sqlstate(), "3D000" | "42501") => {
            DATABASE
        }
        ConnectError::Ended(state) if matches!(state.as_str(), "3D000" | "42501") => DATABASE,
        ConnectError::Server(_)
        | ConnectError::Ended(_)
        | ConnectError::MethodRefused(_)
        | ConnectError::SignIn
        | ConnectError::TooFewRounds { .. }
        | ConnectError::TooManyRounds { .. }
        | ConnectError::BrokenMessage
        | ConnectError::MessageTooLarge { .. }
        | ConnectError::Settings(_) => LOGIN,
    }
}

fn judge(facts: &pg_check::Facts, found: &mut Found) {
    if !facts.usage {
        found.fail_as(READ_TABLES, "no_usage");
    } else if !facts.select {
        found.fail_as(READ_TABLES, "no_select");
    } else {
        found.pass(READ_TABLES);
    }
    if facts.is_replica {
        found.fail_as(CDC_SETUP, "is_replica");
    } else if facts.wal_level != "logical" {
        found.fail_as(CDC_SETUP, "wal_level_not_logical");
    } else if !facts.replication && !facts.superuser {
        found.fail_as(CDC_SETUP, "no_replication_right");
    } else {
        found.pass(CDC_SETUP);
    }
}

#[cfg(test)]
pub(super) mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use super::*;

    fn words(found: &Found) -> Vec<String> {
        let told = |c: Check| match (c.reason, c.sqlstate) {
            (Some(reason), Some(state)) => format!("{reason} {state}"),
            (Some(reason), None) => reason.to_owned(),
            _ => c.result.to_owned(),
        };
        found.report().into_iter().map(told).collect()
    }

    pub(in super::super) fn target(host: &str, tls: &str, tls_ca: Option<&str>) -> Target {
        Target {
            host: host.to_owned(),
            port: 5432,
            database: "d".to_owned(),
            user: "u".to_owned(),
            password: Zeroizing::new("p".to_owned()),
            tls: tls.to_owned(),
            tls_ca: tls_ca.map(str::to_owned),
            refuse: Vec::new(),
            statement_timeout_seconds: 300,
            expires_in_seconds: 30.0,
        }
    }

    #[test]
    fn the_facts_decide_the_last_two_checks() {
        let good = pg_check::Facts {
            usage: true,
            select: true,
            wal_level: "logical".to_owned(),
            replication: true,
            ..pg_check::Facts::default()
        };
        let of = |facts: pg_check::Facts| {
            let mut found = Found::default();
            judge(&facts, &mut found);
            words(&found).split_off(4)
        };
        assert_eq!(of(good.clone()), ["passed", "passed"]);
        for (facts, read, cdc) in [
            (
                pg_check::Facts {
                    usage: false,
                    select: false,
                    ..good.clone()
                },
                "no_usage",
                "passed",
            ),
            (
                pg_check::Facts {
                    select: false,
                    ..good.clone()
                },
                "no_select",
                "passed",
            ),
            (
                pg_check::Facts {
                    is_replica: true,
                    ..good.clone()
                },
                "passed",
                "is_replica",
            ),
            (
                pg_check::Facts {
                    wal_level: "replica".to_owned(),
                    ..good.clone()
                },
                "passed",
                "wal_level_not_logical",
            ),
            (
                pg_check::Facts {
                    replication: false,
                    ..good.clone()
                },
                "passed",
                "no_replication_right",
            ),
            (
                pg_check::Facts {
                    replication: false,
                    superuser: true,
                    ..good.clone()
                },
                "passed",
                "passed",
            ),
        ] {
            assert_eq!(of(facts), [read, cdc]);
        }
    }

    #[test]
    fn a_failed_connection_ends_at_its_check() {
        for (error, check) in [
            (ConnectError::TlsNotOffered, TLS),
            (ConnectError::TlsName, TLS),
            (ConnectError::Timeout, TLS),
            (ConnectError::Lost, TLS),
            (ConnectError::SignIn, LOGIN),
            (ConnectError::Ended("28P01".to_owned()), LOGIN),
            (ConnectError::Ended("53300".to_owned()), LOGIN),
            (ConnectError::Ended("3D000".to_owned()), DATABASE),
            (ConnectError::Ended("42501".to_owned()), DATABASE),
        ] {
            assert_eq!(ended_at(&error), check, "{error}");
        }
    }

    #[test]
    fn the_time_runs_out_at_the_first_check_without_an_answer() {
        let mut found = Found::default();
        found.pass(REACH);
        found.out_of_time();
        assert_eq!(
            words(&found),
            [
                "passed",
                "tcp_timeout",
                "not_run",
                "not_run",
                "not_run",
                "not_run"
            ]
        );
    }

    #[tokio::test]
    async fn an_authority_that_cannot_be_used_opens_no_session() {
        for (tls, ca) in [
            ("verify-ca", None),
            ("verify-ca", Some("")),
            ("verify-full", Some("not a certificate")),
            (
                "verify-full",
                Some("-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n"),
            ),
        ] {
            let mut found = Found::default();
            // No rule is asked and no name looked up: `reach` was not run.
            test(
                &target("db.invalid", tls, ca),
                &Rules::new(Vec::new(), false),
                &mut found,
            )
            .await;
            assert_eq!(
                words(&found),
                [
                    "not_run",
                    "ca_unusable",
                    "not_run",
                    "not_run",
                    "not_run",
                    "not_run"
                ],
                "{tls} {ca:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_refused_address_gets_no_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let port = listener.local_addr().expect("address").port();
        let at = |refuse: &[&str]| Target {
            port,
            refuse: refuse.iter().map(|a| (*a).to_owned()).collect(),
            ..target("127.0.0.1", "verify-full", None)
        };
        let range = || vec!["127.0.0.0/8".parse().expect("a range")];
        for (rules, target, why) in [
            (Rules::new(Vec::new(), true), at(&[]), "the fixed list"),
            (
                Rules::new(Vec::new(), false).with_loopback(),
                at(&[]),
                "this machine's own address",
            ),
            (
                Rules::new(range(), true).with_loopback(),
                at(&[]),
                "the administrator's range",
            ),
            (
                Rules::new(Vec::new(), true).with_loopback(),
                at(&["10.0.0.9", "127.0.0.1"]),
                "the platform's address",
            ),
            (
                Rules::new(Vec::new(), true).with_loopback(),
                at(&["store.internal"]),
                "a platform address that is none",
            ),
        ] {
            let mut found = Found::default();
            test(&target, &rules, &mut found).await;
            assert_eq!(
                words(&found).first().map(String::as_str),
                Some("egress_refused"),
                "{why}"
            );
            let nobody = listener.accept().err().map(|e| e.kind());
            assert_eq!(nobody, Some(std::io::ErrorKind::WouldBlock), "{why}");
        }
    }

    #[tokio::test]
    async fn a_server_without_tls_gets_no_password() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut asked = [0; 8];
            stream
                .read_exact(&mut asked)
                .await
                .expect("the request for TLS");
            stream.write_all(b"N").await.expect("no TLS");
            let mut rest = Vec::new();
            let _ = stream.read_to_end(&mut rest).await;
            rest
        });
        let mut found = Found::default();
        let target = Target {
            port,
            ..target("127.0.0.1", "verify-full", None)
        };
        let rules = Rules::new(Vec::new(), true).with_loopback();
        test(&target, &rules, &mut found).await;
        assert_eq!(
            words(&found),
            [
                "passed",
                "tls_failed",
                "not_run",
                "not_run",
                "not_run",
                "not_run"
            ]
        );
        assert!(server.await.expect("the server").is_empty());
    }
}
