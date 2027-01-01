// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
#![expect(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a test fails by panicking"
)]

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::Endpoint;
use krishiv_platform_types::{PlatformId as _, SandboxId};
use krishiv_sandbox_protocol::{
    Bytes, ControlReply, ControlRequest, Credential, DataReply, DataRequest, FileName, Opened,
    PutFile, PutIdentity, Refusal, RefusalCode, Sensitive, SetDeadline, Status, Stop, UserState,
    VERSION, decode, encode,
};
use rustls::client::ResolvesClientCert;
use rustls::crypto::aws_lc_rs::{default_provider, sign::any_supported_type};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use rustls::server::WebPkiClientVerifier;
use rustls::sign::{CertifiedKey, SingleCertAndKey};
use rustls::{RootCertStore, ServerConfig};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use tokio::net::{TcpListener, UnixListener};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::agent_tls::AgentKey;
use crate::agents::ControlChannels;
use crate::credential::ControlKey;
use crate::seams::{Agent, AgentError, Agents as _};

const SECRET: &str = "a text of the agent";

fn key(number: u8) -> ControlKey {
    ControlKey::new(&Zeroizing::new([number; 32]))
}

fn credential() -> Credential {
    Credential::Control(Sensitive::new("the credential".to_owned()))
}

fn opened() -> ControlReply {
    ControlReply::Opened(Opened { version: VERSION })
}

fn refused(code: RefusalCode) -> ControlReply {
    ControlReply::Refused(Refusal {
        code,
        message: SECRET.to_owned(),
    })
}

fn status() -> Status {
    Status {
        state: UserState::Ready,
        end: None,
        ended_at_ms: None,
        busy: true,
        last_activity_ms: Some(5),
    }
}

/// Reads one request per answer, and gives what it read once the caller is gone.
async fn serve<S>(mut stream: S, answers: Vec<Vec<u8>>) -> Vec<ControlRequest>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut read, mut requests) = (Vec::new(), Vec::new());
    for answer in answers {
        loop {
            if let Some((request, len)) = decode(&read).unwrap() {
                read.drain(..len);
                requests.push(request);
                break;
            }
            if stream.read_buf(&mut read).await.unwrap_or(0) == 0 {
                return requests;
            }
        }
        // In two parts: an answer need not come in one read.
        let (head, tail) = answer.split_at(answer.len().min(3));
        for part in [head, tail] {
            stream.write_all(part).await.unwrap();
            stream.flush().await.unwrap();
            tokio::task::yield_now().await;
        }
    }
    requests
}

struct Socket {
    path: std::path::PathBuf,
    agent: JoinHandle<Vec<ControlRequest>>,
}

impl Drop for Socket {
    fn drop(&mut self) {
        drop(std::fs::remove_file(&self.path));
    }
}

fn socket(answers: Vec<Vec<u8>>) -> Socket {
    let path = std::env::temp_dir().join(format!("ksa-{}", Uuid::now_v7()));
    let listener = UnixListener::bind(&path).unwrap();
    let agent = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        serve(stream, answers).await
    });
    Socket { path, agent }
}

async fn over_unix(
    answers: Vec<Vec<u8>>,
) -> (Socket, SandboxId, Result<Box<dyn Agent>, AgentError>) {
    let socket = socket(answers);
    let sandbox = SandboxId::from_uuid(Uuid::now_v7());
    let channel = Endpoint::Unix(socket.path.clone());
    let agent = ControlChannels::new(key(1), None)
        .connect(&channel, sandbox, credential())
        .await;
    (socket, sandbox, agent)
}

fn frames(replies: &[ControlReply]) -> Vec<Vec<u8>> {
    replies.iter().map(|reply| encode(reply).unwrap()).collect()
}

/// The text of a failure, which never has the agent's own words.
fn why<T>(result: Result<T, AgentError>) -> String {
    match result {
        Err(AgentError::Unavailable(why)) => {
            assert!(!why.contains(SECRET), "{why}");
            why
        }
        Err(AgentError::NotAllowed) => panic!("not allowed"),
        Ok(_) => panic!("it worked"),
    }
}

#[tokio::test]
async fn a_unix_channel_takes_every_request() {
    let replies = [
        opened(),
        ControlReply::Done,
        ControlReply::Done,
        ControlReply::Status(status()),
        ControlReply::Status(status()),
    ];
    let (mut socket, sandbox, agent) = over_unix(frames(&replies)).await;
    let mut agent = agent.unwrap();
    let files = || PutIdentity {
        files: Vec::new(),
        remove: vec![FileName::try_from("old".to_owned()).unwrap()],
    };
    agent.put_identity(files()).await.unwrap();
    let at = Timestamp::from_millisecond(1234).unwrap();
    agent.set_deadline(at).await.unwrap();
    assert_eq!(agent.status().await.unwrap(), status());
    let grace = Duration::from_secs(5);
    assert_eq!(agent.stop(grace).await.unwrap(), status());

    let requests = (&mut socket.agent).await.unwrap();
    let Some((ControlRequest::Open(open), rest)) = requests.split_first() else {
        panic!("the first frame does not open the channel");
    };
    assert_eq!(open.version, VERSION);
    assert_eq!(open.sandbox, sandbox.to_string());
    assert_eq!(open.credential, credential());
    assert_eq!(
        rest,
        [
            ControlRequest::PutIdentity(files()),
            ControlRequest::SetDeadline(SetDeadline { at_ms: 1234 }),
            ControlRequest::Status,
            ControlRequest::Stop(Stop { grace_ms: 5000 }),
        ]
    );
}

#[tokio::test]
async fn a_refused_credential_is_told_from_an_agent_that_fails() {
    let (_socket, _, agent) = over_unix(frames(&[refused(RefusalCode::NotAllowed)])).await;
    assert_eq!(agent.err(), Some(AgentError::NotAllowed));

    let (_socket, _, agent) = over_unix(frames(&[refused(RefusalCode::Internal)])).await;
    assert_eq!(why(agent), "it refused: Internal");
}

#[tokio::test]
async fn an_answer_that_does_not_fit_is_a_failure() {
    let (_socket, _, agent) = over_unix(frames(&[ControlReply::Done])).await;
    assert_eq!(why(agent), "its answer is to another request");

    let other = ControlReply::Opened(Opened {
        version: VERSION + 1,
    });
    let (_socket, _, agent) = over_unix(frames(&[other])).await;
    assert_eq!(why(agent), "it speaks another version");

    let (_socket, _, agent) = over_unix(vec![vec![0xff; 16]]).await;
    assert_eq!(why(agent), "its answer is no frame");

    let (_socket, _, agent) = over_unix(frames(&[opened(), ControlReply::Done])).await;
    let status = agent.unwrap().status().await;
    assert_eq!(why(status), "its answer is to another request");
}

#[tokio::test]
async fn an_agent_that_is_gone_is_a_failure() {
    let (socket, _, agent) = over_unix(frames(&[opened()])).await;
    let mut agent = agent.unwrap();
    why(agent.status().await);
    // The request has no answer, so the next one is not sent either.
    assert_eq!(why(agent.status().await), "the channel is out of step");

    let nowhere = Endpoint::Unix(socket.path.with_extension("none"));
    let channels = ControlChannels::new(key(1), None);
    let agent = channels
        .connect(&nowhere, SandboxId::from_uuid(Uuid::now_v7()), credential())
        .await;
    why(agent);
}

#[tokio::test]
async fn an_answer_nobody_asked_for_ends_the_channel() {
    let mut two = encode(&opened()).unwrap();
    two.extend(encode(&ControlReply::Done).unwrap());
    let (_socket, _, agent) = over_unix(vec![two]).await;
    // The second answer may come with the first or after it: it is never the answer to a later request for `status`.
    why(agent.unwrap().status().await);
}

fn shown(key: &AgentKey) -> (Vec<CertificateDer<'static>>, PrivateKeyDer<'static>) {
    let certificate = CertificateDer::from_pem_slice(key.certificate().unwrap().as_bytes());
    let private = key.private_key().unwrap();
    (
        vec![certificate.unwrap()],
        PrivateKeyDer::from_pem_slice(private.expose().as_bytes()).unwrap(),
    )
}

/// The certificate that `platformd` shows, as a resolver. The listener below trusts just this one.
fn caller(key: &AgentKey) -> Arc<dyn ResolvesClientCert> {
    let (chain, private) = shown(key);
    let key = any_supported_type(&private).unwrap();
    Arc::new(SingleCertAndKey::from(CertifiedKey::new(chain, key)))
}

/// An agent on TCP that shows `own` and takes a caller with the certificate of `trusted`. It gives the requests it read,
/// or nothing when the two did not shake hands.
async fn tcp(
    own: &AgentKey,
    trusted: &AgentKey,
    replies: &[ControlReply],
) -> (SocketAddr, JoinHandle<Option<Vec<ControlRequest>>>) {
    let mut roots = RootCertStore::empty();
    for certificate in shown(trusted).0 {
        roots.add(certificate).unwrap();
    }
    let provider = Arc::new(default_provider());
    let verifier =
        WebPkiClientVerifier::builder_with_provider(Arc::new(roots), Arc::clone(&provider))
            .build()
            .unwrap();
    let (chain, private) = shown(own);
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(chain, private)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let answers = frames(replies);
    let agent = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let stream = acceptor.accept(stream).await.ok()?;
        Some(serve(stream, answers).await)
    });
    (address, agent)
}

#[tokio::test]
async fn over_tcp_both_sides_show_their_keys() {
    let sandbox = SandboxId::from_uuid(Uuid::now_v7());
    let own = key(1).agent_key(sandbox).unwrap();
    let platformd = key(9)
        .agent_key(SandboxId::from_uuid(Uuid::now_v7()))
        .unwrap();
    let replies = [opened(), ControlReply::Status(status())];
    let (address, served) = tcp(&own, &platformd, &replies).await;
    let channels = ControlChannels::new(key(1), Some(caller(&platformd)));
    let channel = Endpoint::Tcp(address);
    let mut agent = channels
        .connect(&channel, sandbox, credential())
        .await
        .unwrap();
    assert_eq!(agent.status().await.unwrap(), status());
    assert_eq!(
        served.await.unwrap().map(|requests| requests.len()),
        Some(2)
    );
}

#[tokio::test]
async fn a_listener_with_another_key_gets_no_frame() {
    let sandbox = SandboxId::from_uuid(Uuid::now_v7());
    let platformd = key(9)
        .agent_key(SandboxId::from_uuid(Uuid::now_v7()))
        .unwrap();
    let others = [
        // Another sandbox of this install, and this sandbox's id in another install.
        key(1)
            .agent_key(SandboxId::from_uuid(Uuid::now_v7()))
            .unwrap(),
        key(2).agent_key(sandbox).unwrap(),
    ];
    for other in others {
        let (address, served) = tcp(&other, &platformd, &[opened()]).await;
        let channels = ControlChannels::new(key(1), Some(caller(&platformd)));
        let channel = Endpoint::Tcp(address);
        why(channels.connect(&channel, sandbox, credential()).await);
        assert_eq!(served.await.unwrap(), None, "no handshake, so no frame");
    }
}

#[tokio::test]
async fn without_a_certificate_no_tcp_connection_is_made() {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let channel = Endpoint::Tcp(listener.local_addr().unwrap());
    let channels = ControlChannels::new(key(1), None);
    let agent = channels
        .connect(&channel, SandboxId::from_uuid(Uuid::now_v7()), credential())
        .await;
    assert_eq!(why(agent), "there is no certificate to show it");
    let accepted = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
    assert!(accepted.is_err(), "nobody connected");
}

/// An agent's data channel: it reads whole requests until `more` says no, and answers then.
async fn data<S>(
    mut stream: S,
    mut more: impl FnMut(&DataRequest) -> Option<Vec<DataReply>>,
) -> Vec<DataRequest>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut read, mut requests) = (Vec::new(), Vec::new());
    loop {
        while let Some((request, len)) = decode::<DataRequest>(&read).unwrap() {
            read.drain(..len);
            let replies = more(&request);
            requests.push(request);
            for reply in replies.into_iter().flatten() {
                let bytes = encode(&reply).unwrap();
                if stream.write_all(&bytes).await.is_err() {
                    return requests;
                }
            }
        }
        if stream.read_buf(&mut read).await.unwrap_or(0) == 0 {
            return requests;
        }
    }
}

struct DataSocket {
    path: std::path::PathBuf,
    agent: JoinHandle<Vec<DataRequest>>,
}

impl Drop for DataSocket {
    fn drop(&mut self) {
        drop(std::fs::remove_file(&self.path));
    }
}

fn data_socket(
    more: impl FnMut(&DataRequest) -> Option<Vec<DataReply>> + Send + 'static,
) -> DataSocket {
    let path = std::env::temp_dir().join(format!("ksa-{}", Uuid::now_v7()));
    let listener = UnixListener::bind(&path).unwrap();
    let agent = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        data(stream, more).await
    });
    DataSocket { path, agent }
}

fn data_opened(request: &DataRequest) -> Option<Vec<DataReply>> {
    matches!(request, DataRequest::Open(_))
        .then(|| vec![DataReply::Opened(Opened { version: VERSION })])
}

fn data_refused(code: RefusalCode) -> DataReply {
    DataReply::Refused(Refusal {
        code,
        message: SECRET.to_owned(),
    })
}

fn sandbox() -> SandboxId {
    SandboxId::from_uuid(Uuid::from_u128(1))
}

async fn put(socket: &DataSocket, content: &[u8]) -> Result<(), AgentError> {
    let channels = ControlChannels::new(key(1), None);
    let channel = Endpoint::Unix(socket.path.clone());
    let path = "in/a.txt".parse().unwrap();
    channels.put_file(&channel, sandbox(), &path, content).await
}

async fn get(replies: Vec<DataReply>, max_size: u64) -> Result<Option<Vec<u8>>, AgentError> {
    let mut replies = Some(replies);
    let socket = data_socket(move |request| match request {
        DataRequest::Get(_) => replies.take(),
        other => data_opened(other),
    });
    let channels = ControlChannels::new(key(1), None);
    let channel = Endpoint::Unix(socket.path.clone());
    let path = "out/a.txt".parse().unwrap();
    channels
        .get_file(&channel, sandbox(), &path, max_size)
        .await
}

#[tokio::test]
async fn a_file_goes_in_whole_and_in_pieces() {
    for len in [0, 5, 64 * 1024, 200_000] {
        let content: Vec<u8> = (0..len).map(|n| (n % 251) as u8).collect();
        let mut socket = data_socket(|request| match request {
            DataRequest::End => Some(vec![DataReply::Done]),
            other => data_opened(other),
        });
        assert_eq!(put(&socket, &content).await, Ok(()));
        let requests = (&mut socket.agent).await.unwrap();
        let DataRequest::Open(open) = &requests[0] else {
            panic!("{:?}", requests[0])
        };
        assert_eq!(
            (open.version, &open.sandbox),
            (VERSION, &sandbox().to_string())
        );
        // What the manager gives the agent in the first control connection.
        assert_eq!(open.control, Some(key(1).credential(sandbox())));
        assert_eq!(
            requests[1],
            DataRequest::Put(PutFile {
                path: "in/a.txt".to_owned(),
                size: len as u64,
                mode: 0o644,
            })
        );
        let sent: Vec<u8> = requests
            .iter()
            .filter_map(|request| match request {
                DataRequest::Chunk(Bytes(piece)) => Some(piece.clone()),
                _ => None,
            })
            .flatten()
            .collect();
        assert!(sent == content, "{len}");
        assert_eq!(requests.last(), Some(&DataRequest::End));
    }
}

/// The agent says no and closes while the content is still on its way: more than a socket holds.
#[tokio::test]
async fn a_refusal_in_the_middle_of_a_file_is_told() {
    let path = std::env::temp_dir().join(format!("ksa-{}", Uuid::now_v7()));
    let listener = UnixListener::bind(&path).unwrap();
    let socket = DataSocket {
        path,
        agent: tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut read = Vec::new();
            for reply in [
                DataReply::Opened(Opened { version: VERSION }),
                data_refused(RefusalCode::TooLarge),
            ] {
                while decode::<DataRequest>(&read).unwrap().is_none() {
                    stream.read_buf(&mut read).await.unwrap();
                }
                let (_, len) = decode::<DataRequest>(&read).unwrap().unwrap();
                read.drain(..len);
                stream.write_all(&encode(&reply).unwrap()).await.unwrap();
            }
            Vec::new()
        }),
    };
    let error = put(&socket, &vec![0; 8 << 20]).await.unwrap_err();
    assert_eq!(
        error,
        AgentError::Unavailable("it refused: TooLarge".to_owned())
    );
}

/// No refusal on the data channel is one of the credential, which would make the manager try the other one.
#[tokio::test]
async fn a_failure_of_the_data_channel_is_never_the_credentials() {
    for answers in [
        vec![data_refused(RefusalCode::NotAllowed)],
        vec![DataReply::Opened(Opened {
            version: VERSION + 1,
        })],
        vec![DataReply::Done],
    ] {
        let mut answers = Some(answers);
        let socket = data_socket(move |_| answers.take());
        let error = put(&socket, b"a").await.unwrap_err();
        assert!(matches!(error, AgentError::Unavailable(_)), "{error:?}");
        assert!(!error.to_string().contains(SECRET), "{error}");
    }
}

#[tokio::test]
async fn a_file_comes_out_whole_or_not_at_all() {
    let chunk = |text: &str| DataReply::Chunk(Bytes(text.into()));
    let whole = get(vec![chunk("ab"), chunk("cd"), DataReply::Done], 4).await;
    assert_eq!(whole, Ok(Some(b"abcd".to_vec())));
    assert_eq!(get(vec![DataReply::Done], 4).await, Ok(Some(Vec::new())));
    let missing = get(vec![data_refused(RefusalCode::NotFound)], 4).await;
    assert_eq!(missing, Ok(None));
    for (replies, why) in [
        (
            vec![data_refused(RefusalCode::TooLarge)],
            "it refused: TooLarge",
        ),
        (
            vec![chunk("ab"), chunk("cde")],
            "it sends more than was asked for",
        ),
        (
            vec![DataReply::Entries(Vec::new())],
            "its answer is to another request",
        ),
    ] {
        assert_eq!(
            get(replies, 4).await,
            Err(AgentError::Unavailable(why.to_owned()))
        );
    }
}
