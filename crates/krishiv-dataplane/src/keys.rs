// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Loads the public keys of the notebook tickets from `platformd`, over its program Unix socket.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use http_body_util::{BodyExt as _, Empty, Limited};
use hyper::{Request, StatusCode, header};
use hyper_util::rt::TokioIo;
use krishiv_platform_kernel_relay::{KeyList, TicketKeys};
use krishiv_platform_types::log::Cause;
use tokio::net::UnixStream;
use tokio::sync::watch;
use tokio::time::{Instant, sleep, sleep_until, timeout};

/// `platformd`'s internal route: the keys as a JSON Web Key Set.
const KEYS_PATH: &str = "/internal/v1/notebook-ticket-keys";

/// The bytes the list may have: some two hundred keys.
const MAX_LIST: usize = 64 * 1024;

/// The bound on one load.
const LOAD_TIMEOUT: Duration = Duration::from_secs(5);

/// When the keys are loaded again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pace {
    /// After a load that went well: so a key that was taken back is gone here by then.
    pub(crate) refresh: Duration,
    /// The least time between a good load and the next when a ticket names an unknown key. Anybody can send such a
    /// ticket.
    pub(crate) wanted: Duration,
    /// After the first load that failed; doubled each time up to `slowest_retry`.
    pub(crate) first_retry: Duration,
    /// The longest pause between loads that fail.
    pub(crate) slowest_retry: Duration,
    /// How long keys are used after the last good load. `platformd` can be away for a short time; a key that was
    /// taken back meanwhile must not be good for longer than this and one `slowest_retry`.
    pub(crate) oldest: Duration,
}

impl Pace {
    /// The program's.
    pub(crate) const PROGRAM: Self = Self {
        refresh: Duration::from_secs(300),
        wanted: Duration::from_secs(10),
        first_retry: Duration::from_secs(1),
        slowest_retry: Duration::from_secs(30),
        oldest: Duration::from_secs(3600),
    };
}

/// The task that keeps [`TicketKeys`] current.
pub(crate) struct KeyLoader {
    socket: PathBuf,
    keys: Arc<TicketKeys>,
    ready: watch::Sender<bool>,
    pace: Pace,
}

impl KeyLoader {
    /// A loader that sets `ready` to whether there is a key.
    pub(crate) const fn new(
        socket: PathBuf,
        keys: Arc<TicketKeys>,
        ready: watch::Sender<bool>,
        pace: Pace,
    ) -> Self {
        Self {
            socket,
            keys,
            ready,
            pace,
        }
    }

    /// Loads the keys now and then again, forever. A load that fails keeps the keys there are until they are too old.
    pub(crate) async fn run(self) {
        let mut retry = self.pace.first_retry;
        let mut loaded: Option<Instant> = None;
        loop {
            match self.load().await {
                Ok(()) => {
                    loaded = Some(Instant::now());
                    retry = self.pace.first_retry;
                    let earliest = Instant::now() + self.pace.wanted;
                    let wanted = async {
                        self.keys.reload_wanted().await;
                        sleep_until(earliest).await;
                    };
                    tokio::select! {
                        () = sleep(self.pace.refresh) => {}
                        () = wanted => {}
                    }
                }
                Err(cause) => {
                    tracing::warn!(cause = %cause, "the keys of the notebook tickets were not loaded");
                    if loaded.is_some_and(|at| at.elapsed() >= self.pace.oldest) {
                        loaded = None;
                        self.keys.replace(&KeyList { keys: Vec::new() });
                        self.ready.send_replace(false);
                        tracing::warn!(
                            "the keys of the notebook tickets are too old and no longer used"
                        );
                    }
                    sleep(retry).await;
                    retry = (retry * 2).min(self.pace.slowest_retry);
                }
            }
        }
    }

    async fn load(&self) -> Result<(), Cause> {
        let list = timeout(LOAD_TIMEOUT, self.fetch())
            .await
            .map_err(|_| Cause::new("no answer in time"))??;
        let unusable = self.keys.replace(&list).len();
        let usable = list.keys.len().saturating_sub(unusable);
        self.ready.send_replace(usable > 0);
        if unusable > 0 {
            tracing::warn!(
                cause = %Cause::new("unusable keys: ").number(unusable),
                "a key of the notebook tickets is not usable"
            );
        }
        if usable == 0 {
            return Err(Cause::new("the list has no usable key"));
        }
        Ok(())
    }

    async fn fetch(&self) -> Result<KeyList, Cause> {
        let stream = UnixStream::connect(&self.socket)
            .await
            .map_err(|e| Cause::new("connect: ").io_kind(e.kind()))?;
        let (mut sender, driver) =
            hyper::client::conn::http1::handshake::<_, Empty<Bytes>>(TokioIo::new(stream))
                .await
                .map_err(|_| Cause::new("handshake"))?;
        let exchange = async {
            let request = Request::get(KEYS_PATH)
                .header(header::HOST, "platformd")
                .body(Empty::new())
                .map_err(|_| Cause::new("request"))?;
            let answer = sender
                .send_request(request)
                .await
                .map_err(|_| Cause::new("no answer"))?;
            if answer.status() != StatusCode::OK {
                return Err(Cause::new("status ").number(answer.status().as_u16().into()));
            }
            let body = Limited::new(answer.into_body(), MAX_LIST)
                .collect()
                .await
                .map_err(|_| Cause::new("the body ended early or is too large"))?;
            serde_json::from_slice(&body.to_bytes()).map_err(|_| Cause::new("not a key list"))
        };
        // Both in this task: when the load is given up, nothing of the connection stays behind.
        let mut exchange = std::pin::pin!(exchange);
        tokio::select! {
            answer = &mut exchange => answer,
            // The connection can end just before its last bytes are read here.
            _ = driver => exchange.await,
        }
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use krishiv_platform_kernel_relay::TicketError;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::UnixListener;

    use super::*;

    /// The base point of P-256: a valid public key that nobody signs with here.
    const LIST: &str = r#"{"keys":[{"kty":"EC","crv":"P-256","use":"sig","alg":"ES256","kid":"k1",
        "x":"axfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpY","y":"T-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU"}]}"#;

    const LONG: Duration = Duration::from_secs(600);
    const SHORT: Duration = Duration::from_millis(20);

    struct Fake {
        socket: PathBuf,
        loads: Arc<AtomicUsize>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.socket);
        }
    }

    /// A `platformd` that gives these answers, the last one again and again.
    fn platformd(name: &str, answers: Vec<(u16, String)>) -> Fake {
        // A test's own file name in the shared directory; nothing trusts what is there.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let socket = std::env::temp_dir().join(format!("kdp-{name}-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).expect("bind");
        let loads = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&loads);
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.expect("accept");
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(stream.read_u8().await.expect("a head"));
                }
                assert!(head.starts_with(b"GET /internal/v1/notebook-ticket-keys HTTP/1.1\r\n"));
                let n = counted.fetch_add(1, Ordering::SeqCst);
                let (status, body) = answers.get(n).or(answers.last()).expect("an answer");
                let text = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(text.as_bytes()).await;
            }
        });
        Fake { socket, loads }
    }

    fn start(socket: &Path, pace: Pace) -> (Arc<TicketKeys>, watch::Receiver<bool>) {
        let keys = Arc::new(TicketKeys::new());
        let (ready, is_ready) = watch::channel(false);
        tokio::spawn(KeyLoader::new(socket.to_owned(), Arc::clone(&keys), ready, pace).run());
        (keys, is_ready)
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        timeout(Duration::from_secs(20), async {
            while !done() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| assert!(done(), "{what}"));
    }

    /// The refusal of a ticket in form that names the key `k2`.
    fn unknown_key(keys: &TicketKeys) -> TicketError {
        let part = |text: &str| URL_SAFE_NO_PAD.encode(text);
        let token = format!(
            "{}.{}.{}",
            part(r#"{"alg":"ES256","typ":"JWT","kid":"k2"}"#),
            part("{}"),
            URL_SAFE_NO_PAD.encode([1; 64])
        );
        keys.verify(&token, SystemTime::now()).expect_err("refused")
    }

    #[tokio::test]
    async fn failed_loads_are_tried_again_until_one_is_good() {
        let fake = platformd(
            "retry",
            vec![
                (503, String::new()),
                (200, "{}".to_owned()),
                (200, " ".repeat(MAX_LIST + 1)),
                (200, r#"{"keys":[]}"#.to_owned()),
                (200, LIST.to_owned()),
            ],
        );
        let pace = Pace {
            refresh: LONG,
            wanted: LONG,
            first_retry: Duration::from_millis(1),
            slowest_retry: SHORT,
            oldest: LONG,
        };
        let (_keys, mut ready) = start(&fake.socket, pace);
        timeout(Duration::from_secs(20), ready.wait_for(|r| *r))
            .await
            .expect("in time")
            .expect("ready");
        assert_eq!(fake.loads.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn an_unknown_key_loads_the_list_again_after_the_pause_only() {
        let fake = platformd("wanted", vec![(200, LIST.to_owned())]);
        let pace = Pace {
            refresh: LONG,
            wanted: Duration::from_millis(400),
            first_retry: LONG,
            slowest_retry: LONG,
            oldest: LONG,
        };
        let (keys, mut ready) = start(&fake.socket, pace);
        ready.wait_for(|r| *r).await.expect("ready");
        let loaded = Instant::now();
        for _ in 0..50 {
            assert_eq!(unknown_key(&keys), TicketError::UnknownKey);
        }
        until("a second load", || fake.loads.load(Ordering::SeqCst) == 2).await;
        assert!(loaded.elapsed() >= Duration::from_millis(350));
    }

    #[tokio::test]
    async fn a_list_without_keys_takes_the_old_ones_back_and_a_failure_does_not() {
        let fake = platformd(
            "revoked",
            vec![
                (200, LIST.to_owned()),
                (500, String::new()),
                (200, r#"{"keys":[]}"#.to_owned()),
            ],
        );
        let pace = Pace {
            refresh: SHORT,
            wanted: LONG,
            first_retry: Duration::from_millis(300),
            slowest_retry: LONG,
            oldest: LONG,
        };
        let (_keys, mut ready) = start(&fake.socket, pace);
        ready.wait_for(|r| *r).await.expect("ready");
        until("the failed load", || fake.loads.load(Ordering::SeqCst) == 2).await;
        sleep(SHORT).await;
        assert!(*ready.borrow(), "a failed load keeps the keys");
        timeout(Duration::from_secs(20), ready.wait_for(|r| !*r))
            .await
            .expect("in time")
            .expect("not ready");
    }

    #[tokio::test]
    async fn keys_that_were_not_loaded_again_in_time_are_dropped() {
        let fake = platformd("old", vec![(200, LIST.to_owned()), (500, String::new())]);
        let pace = Pace {
            refresh: SHORT,
            wanted: LONG,
            first_retry: SHORT,
            slowest_retry: SHORT,
            oldest: Duration::from_millis(400),
        };
        let (keys, mut ready) = start(&fake.socket, pace);
        ready.wait_for(|r| *r).await.expect("ready");
        let loaded = Instant::now();
        assert_eq!(unknown_key(&keys), TicketError::UnknownKey);
        timeout(Duration::from_secs(20), ready.wait_for(|r| !*r))
            .await
            .expect("in time")
            .expect("not ready");
        assert!(loaded.elapsed() >= Duration::from_millis(350), "not before");
        assert_eq!(unknown_key(&keys), TicketError::NoKeys);
        assert!(fake.loads.load(Ordering::SeqCst) > 2, "the loads go on");
    }
}
