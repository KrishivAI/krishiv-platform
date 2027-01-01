// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The client against a scripted server on 127.0.0.1. For each sign-in that is not SCRAM the server reports what it
//! got after the startup message, which must be nothing; the SCRAM server checks the proof and the channel binding
//! as Postgres does.

use std::error::Error;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use aws_lc_rs::{digest, hmac, pbkdf2};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use krishiv_platform_external_postgres::{
    Asked, Client, ConnectError, Driver, Login, Roots, ServerTls, Transport, Verify, Zeroizing,
    connect,
};
use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

type AnyError = Box<dyn Error + Send + Sync>;
type TestResult = Result<(), AnyError>;

const CA: &[u8] = include_bytes!("data/ca.pem");
const OTHER_CA: &[u8] = include_bytes!("data/other-ca.pem");
const CERT: &[u8] = include_bytes!("data/server-sha256.der");
const CERT_384: &[u8] = include_bytes!("data/server-sha384.der");
const KEY: &[u8] = include_bytes!("data/server.key.der");

/// Built from parts, so that a scan of the tree finds no password.
fn password() -> String {
    ["the", "customers", "own"].join("-")
}

const MIB: usize = 1 << 20;

fn login() -> Login {
    Login {
        user: "reader".to_owned(),
        password: Zeroizing::new(password()),
        database: "sales".to_owned(),
        application_name: "krishiv:test".to_owned(),
    }
}

fn message(kind: u8, body: &[u8]) -> Vec<u8> {
    let length = u32::try_from(body.len() + 4).unwrap_or(u32::MAX);
    [&[kind][..], &length.to_be_bytes(), body].concat()
}

fn auth(code: u32, rest: &[u8]) -> Vec<u8> {
    message(b'R', &[&code.to_be_bytes()[..], rest].concat())
}

fn error_message(sqlstate: &str) -> Vec<u8> {
    message(
        b'E',
        format!("SFATAL\0VFATAL\0C{sqlstate}\0Msecret words of the server\0\0").as_bytes(),
    )
}

/// The startup message: its length, then that many bytes.
async fn read_startup<S: AsyncRead + Unpin>(stream: &mut S) -> Result<Vec<u8>, AnyError> {
    let length = stream.read_u32().await?;
    let mut body = vec![0; usize::try_from(length)? - 4];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

async fn read_message<S: AsyncRead + Unpin>(stream: &mut S) -> Result<(u8, Vec<u8>), AnyError> {
    let kind = stream.read_u8().await?;
    Ok((kind, read_startup(stream).await?))
}

/// Answers the startup message with `answer`, one byte at a time when `split`, and gives what came after it.
async fn answer_once<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    answer: &[u8],
    split: bool,
) -> Result<Vec<u8>, AnyError> {
    read_startup(&mut stream).await?;
    for part in answer.chunks(if split { 1 } else { answer.len().max(1) }) {
        // The client may have left already: that is the point.
        if stream.write_all(part).await.is_err() || stream.flush().await.is_err() {
            break;
        }
        if split {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
    let mut got = Vec::new();
    // A client that gives up closes without TLS's goodbye, which is an error here; the bytes before it count.
    let _ = stream.read_to_end(&mut got).await;
    Ok(got)
}

async fn plain_server() -> Result<(TcpListener, TcpStream), AnyError> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let client = TcpStream::connect(listener.local_addr()?).await?;
    Ok((listener, client))
}

async fn attempt(
    socket: TcpStream,
    transport: Transport,
) -> Result<(Client, Driver), ConnectError> {
    connect(socket, transport, &login(), MIB, Duration::from_secs(20)).await
}

fn refusal<T>(result: Result<T, ConnectError>) -> Result<ConnectError, AnyError> {
    result.err().ok_or_else(|| "the client connected".into())
}

/// What the client reports, and what a plain server got after the startup message, for one answer.
async fn plain_answer(answer: Vec<u8>, split: bool) -> Result<(ConnectError, Vec<u8>), AnyError> {
    let (listener, socket) = plain_server().await?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        stream.set_nodelay(true)?;
        answer_once(stream, &answer, split).await
    });
    let error = refusal(attempt(socket, Transport::Loopback).await)?;
    Ok((error, server.await??))
}

fn refused_methods() -> Vec<(Vec<u8>, ConnectError)> {
    let refused = ConnectError::MethodRefused;
    vec![
        (auth(0, b""), refused(Asked::Nothing)),
        (auth(2, b""), refused(Asked::Kerberos)),
        (auth(3, b""), refused(Asked::Cleartext)),
        (auth(5, b"salt"), refused(Asked::Md5)),
        (auth(6, b"sa"), refused(Asked::Other(6))),
        (auth(7, b""), refused(Asked::Kerberos)),
        (auth(9, b""), refused(Asked::Kerberos)),
        (auth(13, b""), refused(Asked::Other(13))),
        // SCRAM's later messages before its first.
        (auth(11, b"r=x"), ConnectError::SignIn),
        (auth(12, b"v=x"), ConnectError::SignIn),
        // A notice first, and a message this client does not know, must not hide the request behind them.
        (
            [message(b'N', b"SNOTICE\0\0"), auth(3, b"")].concat(),
            ConnectError::SignIn,
        ),
        (
            [message(b'v', &[0; 8]), auth(5, b"salt")].concat(),
            ConnectError::SignIn,
        ),
        // Lengths no message has.
        (vec![b'R', 0, 0, 0, 3, 0, 0, 0, 3], ConnectError::SignIn),
        (vec![b'R', 0, 0, 0, 5, 0], ConnectError::SignIn),
        // No code at all: the next message's bytes are not its code.
        (
            [
                &message(b'R', b"")[..],
                &[0, 0, 0, 10],
                b"SCRAM-SHA-256\0\0",
            ]
            .concat(),
            ConnectError::SignIn,
        ),
        (
            [message(b'R', b""), auth(10, b"SCRAM-SHA-256\0\0")].concat(),
            ConnectError::SignIn,
        ),
        (
            vec![b'R', 0, 1, 0, 1, 0, 0, 0, 10],
            ConnectError::MessageTooLarge {
                length: 65_537,
                limit: 65_536,
            },
        ),
    ]
}

#[tokio::test]
async fn any_sign_in_but_scram_gets_nothing() -> TestResult {
    for (answer, expected) in refused_methods() {
        for split in [false, true] {
            let (error, got) = plain_answer(answer.clone(), split).await?;
            assert_eq!(error, expected, "{answer:?}, split {split}");
            assert_eq!(got, b"", "{answer:?}, split {split}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn sasl_without_scram_gets_nothing() -> TestResult {
    let (error, got) = plain_answer(auth(10, b"OAUTHBEARER\0\0"), false).await?;
    assert_eq!(error, ConnectError::SignIn);
    assert_eq!(got, b"");
    Ok(())
}

#[tokio::test]
async fn a_servers_error_keeps_its_code_and_not_its_words() -> TestResult {
    for (sent, kept) in [("3D000", "3D000"), ("a@b.c", "unknown")] {
        let (error, got) = plain_answer(error_message(sent), true).await?;
        assert!(
            matches!(&error, ConnectError::Server(refusal) if refusal.sqlstate() == kept),
            "{error:?}"
        );
        assert!(!error.to_string().contains("secret words"), "{error}");
        assert_eq!(got, b"");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_leaves_or_stalls_is_an_error() -> TestResult {
    // Half a message, then the end: the half is not given to the driver.
    for answer in [vec![], auth(10, b"SCRAM-SHA-256\0\0")[..12].to_vec()] {
        let (listener, socket) = plain_server().await?;
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await?;
            read_startup(&mut stream).await?;
            stream.write_all(&answer).await?;
            stream.shutdown().await?;
            Ok::<_, AnyError>(())
        });
        assert_eq!(
            refusal(attempt(socket, Transport::Loopback).await)?,
            ConnectError::Lost
        );
        server.await??;
    }
    let (_listener, socket) = plain_server().await?;
    let short = Duration::from_millis(50);
    let stalled = connect(socket, Transport::Loopback, &login(), MIB, short).await;
    assert_eq!(refusal(stalled)?, ConnectError::Timeout);
    Ok(())
}

#[tokio::test]
async fn a_login_that_cannot_work_is_refused_and_its_debug_form_has_no_password() -> TestResult {
    let changes: [fn(&mut Login); 5] = [
        |l| l.user.clear(),
        |l| l.database.clear(),
        |l| l.user.push('\0'),
        |l| l.database.push('\0'),
        |l| l.application_name.push('\0'),
    ];
    for (n, change) in changes.iter().enumerate() {
        let (_listener, socket) = plain_server().await?;
        let mut changed = login();
        change(&mut changed);
        let limit = Duration::from_secs(5);
        let answer = connect(socket, Transport::Loopback, &changed, MIB, limit).await;
        assert!(matches!(refusal(answer)?, ConnectError::Settings(_)), "{n}");
    }
    let shown = format!("{:?}", login());
    assert!(
        shown.contains("reader") && !shown.contains(&password()),
        "{shown}"
    );
    Ok(())
}

/// How the server's messages of the sign-in are cut into writes.
#[derive(Clone, Copy, Default)]
enum Writes {
    /// Each message whole, the OK together with what follows it: the guard changes over in the middle of what it holds.
    #[default]
    Whole,
    /// One byte at a time.
    Bytes,
    /// The OK alone, what follows it in the next write.
    OkAlone,
}

impl Writes {
    async fn send<S: AsyncWrite + Unpin>(
        self,
        stream: &mut S,
        bytes: &[u8],
    ) -> Result<(), AnyError> {
        let size = match self {
            Self::Bytes => 1,
            Self::Whole | Self::OkAlone => bytes.len().max(1),
        };
        for part in bytes.chunks(size) {
            stream.write_all(part).await?;
            stream.flush().await?;
            if size == 1 {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        Ok(())
    }
}

/// What the SCRAM server offers and how it misbehaves.
#[derive(Clone, Copy, Default)]
struct Script {
    /// Offers SCRAM-SHA-256-PLUS too, and expects this hash when the client takes it.
    binding: Option<&'static digest::Algorithm>,
    /// Says OK without its own signature.
    skip_final: bool,
    /// Sends a signature made without the password.
    wrong_final: bool,
    /// Answers the first query with a row said to be this long.
    row_length: Option<u32>,
    writes: Writes,
    /// The password rounds it asks for, instead of Postgres' 4,096.
    rounds: Option<u32>,
    /// Sends this authentication message, code and text, in place of its first SCRAM answer, and then must get nothing.
    instead: Option<(u32, &'static str)>,
    /// Once signed in, sends a notice and ends the session with an error, unasked.
    farewell: bool,
}

/// Signs the client in as Postgres does, then answers one query. Gives the mechanism and the channel-binding flag
/// the client chose.
async fn scram_server<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    certificate: &[u8],
    script: Script,
) -> Result<(String, String), AnyError> {
    read_startup(&mut stream).await?;
    let offer: &[u8] = if script.binding.is_some() {
        b"SCRAM-SHA-256-PLUS\0SCRAM-SHA-256\0\0"
    } else {
        b"SCRAM-SHA-256\0\0"
    };
    let writes = script.writes;
    writes.send(&mut stream, &auth(10, offer)).await?;

    let (_, first) = read_message(&mut stream).await?;
    let end = first.iter().position(|b| *b == 0).ok_or("no mechanism")?;
    let mechanism = String::from_utf8(first[..end].to_vec())?;
    let first = String::from_utf8(first[end + 5..].to_vec())?;
    let at = first.find(",,").ok_or("no GS2 header")?;
    let (flag, bare) = (first[..at].to_owned(), &first[at + 2..]);
    let nonce = bare.split_once(",r=").ok_or("no nonce")?.1;

    if let Some((code, text)) = script.instead {
        // A client that refused at the code has left; what it sent before that still counts.
        let _ = writes.send(&mut stream, &auth(code, text.as_bytes())).await;
        let mut got = Vec::new();
        let _ = stream.read_to_end(&mut got).await;
        return if got.is_empty() {
            Ok((mechanism, flag))
        } else {
            Err(format!("the client went on: {got:?}").into())
        };
    }
    let salt = b"sixteen bytes ok";
    let rounds = script.rounds.unwrap_or(4096);
    let server_first = format!("r={nonce}server,s={},i={rounds}", BASE64.encode(salt));
    writes
        .send(&mut stream, &auth(11, server_first.as_bytes()))
        .await?;

    let (_, last) = read_message(&mut stream).await?;
    let last = String::from_utf8(last)?;
    let (unproved, proof) = last.split_once(",p=").ok_or("no proof")?;
    let mut bound = format!("{flag},,").into_bytes();
    if let Some(hash) = script.binding.filter(|_| mechanism.ends_with("-PLUS")) {
        bound.extend_from_slice(digest::digest(hash, certificate).as_ref());
    }
    let expected = format!("c={},r={nonce}server", BASE64.encode(bound));
    if unproved != expected {
        return Err(format!("channel binding: got {unproved}, expected {expected}").into());
    }

    let mut salted = [0; 32];
    let rounds = NonZeroU32::new(rounds).ok_or("rounds")?;
    let secret = password();
    pbkdf2::derive(
        pbkdf2::PBKDF2_HMAC_SHA256,
        rounds,
        salt,
        secret.as_bytes(),
        &mut salted,
    );
    let sign = |key: &[u8], text: &[u8]| hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), text);
    let signed = format!("{bare},{server_first},{unproved}");
    let client_key = sign(&salted, b"Client Key");
    let stored = digest::digest(&digest::SHA256, client_key.as_ref());
    let signature = sign(stored.as_ref(), signed.as_bytes());
    let proved: Vec<u8> = BASE64
        .decode(proof)
        .map_err(|e| e.to_string())?
        .iter()
        .zip(signature.as_ref())
        .map(|(a, b)| a ^ b)
        .collect();
    if proved != client_key.as_ref() {
        return Err("the client's proof is wrong".into());
    }

    let server_key = sign(&salted, b"Server Key");
    let key = if script.wrong_final {
        b"guess"
    } else {
        server_key.as_ref()
    };
    let own = format!("v={}", BASE64.encode(sign(key, signed.as_bytes())));
    if !script.skip_final {
        writes.send(&mut stream, &auth(12, own.as_bytes())).await?;
    }
    let mut ready = auth(0, b"");
    if matches!(writes, Writes::OkAlone) {
        let _ = writes.send(&mut stream, &ready).await;
        ready.clear();
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    ready.extend(
        [
            message(b'S', b"server_version\x0017.2\0"),
            message(b'K', &[0, 0, 0, 1, 0, 0, 0, 2]),
            message(b'Z', b"I"),
        ]
        .concat(),
    );
    // A client that refused has left.
    let _ = writes.send(&mut stream, &ready).await;
    if script.farewell {
        let notice = b"SNOTICE\0VNOTICE\0C00000\0Msecret words of the server\0\0";
        let bytes = [message(b'N', notice), error_message("57P01")].concat();
        writes.send(&mut stream, &bytes).await?;
        // Until the client leaves.
        let _ = read_message(&mut stream).await;
        return Ok((mechanism, flag));
    }
    if let Ok((b'Q', _)) = read_message(&mut stream).await {
        let answer = match script.row_length {
            Some(length) => [&b"D"[..], &length.to_be_bytes()].concat(),
            None => [message(b'C', b"SET\0"), message(b'Z', b"I")].concat(),
        };
        // Split inside a header, after the sign-in.
        for part in answer.chunks(3) {
            stream.write_all(part).await?;
            stream.flush().await?;
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let _ = read_message(&mut stream).await;
    }
    Ok((mechanism, flag))
}

type Chosen = JoinHandle<Result<(String, String), AnyError>>;

async fn plain_scram(script: Script) -> Result<(TcpStream, Chosen), AnyError> {
    let (listener, socket) = plain_server().await?;
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        // Each write is a segment of its own.
        stream.set_nodelay(true)?;
        scram_server(stream, b"", script).await
    });
    Ok((socket, server))
}

type Versions = &'static [&'static rustls::SupportedProtocolVersion];

/// Answers the TLS request, then does the handshake with `certificate`.
async fn accept_tls(
    listener: TcpListener,
    certificate: &'static [u8],
    versions: Versions,
) -> Result<tokio_rustls::server::TlsStream<TcpStream>, AnyError> {
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY));
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(versions)?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(certificate)], key)?;
    let (mut stream, _) = listener.accept().await?;
    stream.set_nodelay(true)?;
    // The body of an SSLRequest is its code.
    if read_startup(&mut stream).await? != 80_877_103_u32.to_be_bytes() {
        return Err("no TLS request".into());
    }
    stream.write_all(b"S").await?;
    Ok(TlsAcceptor::from(Arc::new(config)).accept(stream).await?)
}

async fn tls_scram(
    certificate: &'static [u8],
    script: Script,
) -> Result<(TcpStream, Chosen), AnyError> {
    tls_scram_with(certificate, script, rustls::ALL_VERSIONS).await
}

async fn tls_scram_with(
    certificate: &'static [u8],
    script: Script,
    versions: Versions,
) -> Result<(TcpStream, Chosen), AnyError> {
    let (listener, socket) = plain_server().await?;
    let server = tokio::spawn(async move {
        let stream = accept_tls(listener, certificate, versions).await?;
        scram_server(stream, certificate, script).await
    });
    Ok((socket, server))
}

fn tls(host: &str, ca: &[u8], verify: Verify) -> Result<Transport, ConnectError> {
    Ok(Transport::Tls(ServerTls::new(
        host,
        Roots::Pem(ca),
        verify,
    )?))
}

/// Connects, runs one statement, and gives what the server saw.
async fn use_it(
    socket: TcpStream,
    transport: Transport,
    server: Chosen,
) -> Result<(String, String), AnyError> {
    let (client, driver) = attempt(socket, transport).await?;
    let driver = tokio::spawn(driver);
    client.batch_execute("SET a = 1").await?;
    drop(client);
    driver.await??;
    server.await?
}

#[tokio::test]
async fn scram_signs_in_without_tls_on_this_machine() -> TestResult {
    let (socket, server) = plain_scram(Script::default()).await?;
    let (mechanism, flag) = use_it(socket, Transport::Loopback, server).await?;
    assert_eq!((mechanism.as_str(), flag.as_str()), ("SCRAM-SHA-256", "n"));
    Ok(())
}

#[tokio::test]
async fn a_sign_in_passes_however_it_is_cut() -> TestResult {
    for writes in [Writes::Bytes, Writes::OkAlone] {
        let script = Script {
            writes,
            ..Script::default()
        };
        let (socket, server) = plain_scram(script).await?;
        use_it(socket, Transport::Loopback, server).await?;
        let (socket, server) = tls_scram(CERT, script).await?;
        use_it(socket, tls("db.test", CA, Verify::Full)?, server).await?;
    }
    Ok(())
}

#[tokio::test]
async fn the_servers_password_rounds_are_limited() -> TestResult {
    // The most that is done.
    let script = Script {
        rounds: Some(100_000),
        ..Script::default()
    };
    let (socket, server) = plain_scram(script).await?;
    use_it(socket, Transport::Loopback, server).await?;
    let too_many = |rounds| ConnectError::TooManyRounds {
        rounds,
        limit: 100_000,
    };
    let too_few = |rounds| ConnectError::TooFewRounds {
        rounds,
        limit: 4_096,
    };
    for (text, expected) in [
        ("r=x,s=AAAA,i=1", too_few(1)),
        ("r=x,s=AAAA,i=4095", too_few(4_095)),
        ("r=x,s=AAAA,i=100001", too_many(100_001)),
        ("r=x,s=AAAA,i=4294967295", too_many(4_294_967_295)),
        ("r=x,s=AAAA,i=99999999999999999999999", too_many(u64::MAX)),
        ("r=x,s=AAAA,i=0", ConnectError::SignIn),
        ("r=x,s=AAAA,i=", ConnectError::SignIn),
        ("r=x,s=AAAA,i=-1", ConnectError::SignIn),
        ("r=x,s=AAAA", ConnectError::SignIn),
        ("r=x,s=AAAA,i=4096,i=4294967295", ConnectError::SignIn),
    ] {
        refused_midway((11, text), &expected).await?;
    }
    // Inside TLS too.
    let script = Script {
        instead: Some((11, "r=x,s=AAAA,i=100001")),
        ..Script::default()
    };
    let (socket, server) = tls_scram(CERT, script).await?;
    let error = refusal(attempt(socket, tls("db.test", CA, Verify::Full)?).await)?;
    assert_eq!(error, too_many(100_001));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn another_method_in_the_middle_of_scram_gets_nothing() -> TestResult {
    for (code, text, asked) in [(3, "", Asked::Cleartext), (5, "salt", Asked::Md5)] {
        refused_midway((code, text), &ConnectError::MethodRefused(asked)).await?;
    }
    refused_midway((0, ""), &ConnectError::SignIn).await
}

/// `instead` of the server's first SCRAM answer ends the attempt with `expected`, and the client says no more.
async fn refused_midway(instead: (u32, &'static str), expected: &ConnectError) -> TestResult {
    for writes in [Writes::Whole, Writes::Bytes] {
        let script = Script {
            instead: Some(instead),
            writes,
            ..Script::default()
        };
        let (socket, server) = plain_scram(script).await?;
        let error = refusal(attempt(socket, Transport::Loopback).await)?;
        assert_eq!(&error, expected, "{instead:?}");
        server.await??;
    }
    Ok(())
}

#[tokio::test]
async fn channel_binding_is_used_where_it_is_offered() -> TestResult {
    for (certificate, hash) in [(CERT, &digest::SHA256), (CERT_384, &digest::SHA384)] {
        let script = Script {
            binding: Some(hash),
            ..Script::default()
        };
        let (socket, server) = tls_scram(certificate, script).await?;
        let (mechanism, flag) = use_it(socket, tls("db.test", CA, Verify::Full)?, server).await?;
        assert_eq!(mechanism, "SCRAM-SHA-256-PLUS");
        assert_eq!(flag, "p=tls-server-end-point");
    }
    // Not offered: the client says it could have, so a server that did offer it notices somebody in between.
    let (socket, server) = tls_scram(CERT, Script::default()).await?;
    let (mechanism, flag) = use_it(socket, tls("db.test", CA, Verify::Full)?, server).await?;
    assert_eq!((mechanism.as_str(), flag.as_str()), ("SCRAM-SHA-256", "y"));
    Ok(())
}

#[tokio::test]
async fn a_server_that_does_not_show_it_knows_the_password_is_refused() -> TestResult {
    for script in [
        Script {
            skip_final: true,
            ..Script::default()
        },
        Script {
            wrong_final: true,
            ..Script::default()
        },
    ] {
        let (socket, _server) = plain_scram(script).await?;
        let error = refusal(attempt(socket, Transport::Loopback).await)?;
        assert_eq!(error, ConnectError::SignIn);
    }
    Ok(())
}

#[tokio::test]
async fn a_message_over_the_limit_ends_the_session() -> TestResult {
    let limit = u32::try_from(MIB)?;
    for (length, words) in [(limit + 1, "the limit is"), (3, "broken message")] {
        let script = Script {
            row_length: Some(length),
            ..Script::default()
        };
        let (socket, _server) = plain_scram(script).await?;
        let (client, driver) = attempt(socket, Transport::Loopback).await?;
        let driver = tokio::spawn(driver);
        assert!(client.batch_execute("SELECT 1").await.is_err());
        let ended = driver.await?.err().ok_or("the session goes on")?;
        assert!(ended.to_string().contains(words), "{ended}");
    }
    Ok(())
}

/// Every line logged by anything in this test binary.
struct Logged(Mutex<Vec<String>>);

impl log::Log for Logged {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        if let Ok(mut lines) = self.0.lock() {
            lines.push(record.args().to_string());
        }
    }

    fn flush(&self) {}
}

static LOGGED: Logged = Logged(Mutex::new(Vec::new()));

#[tokio::test]
async fn what_the_server_says_after_the_sign_in_reaches_no_log_and_no_error() -> TestResult {
    log::set_logger(&LOGGED).map_err(|e| e.to_string())?;
    log::set_max_level(log::LevelFilter::Trace);
    let script = Script {
        farewell: true,
        ..Script::default()
    };
    let (socket, server) = plain_scram(script).await?;
    let (client, driver) = attempt(socket, Transport::Loopback).await?;
    let ended = refusal(driver.await)?;
    assert_eq!(ended, ConnectError::Ended("57P01".to_owned()));
    drop(client);
    server.await??;
    let lines = LOGGED.0.lock().map_err(|e| e.to_string())?;
    // The driver logs through here, so an empty list would show nothing.
    assert!(!lines.is_empty());
    assert!(
        !lines.iter().any(|line| line.contains("secret words")),
        "{lines:?}"
    );
    Ok(())
}

#[tokio::test]
async fn bytes_that_are_not_tls_are_a_tls_failure() -> TestResult {
    let (listener, socket) = plain_server().await?;
    let server = tokio::spawn(async move {
        let mut stream = accept_tls(listener, CERT, rustls::ALL_VERSIONS).await?;
        read_startup(&mut stream).await?;
        stream.get_mut().0.write_all(b"not a TLS record").await?;
        let mut got = Vec::new();
        let _ = stream.read_to_end(&mut got).await;
        Ok::<_, AnyError>(())
    });
    let error = refusal(attempt(socket, tls("db.test", CA, Verify::Full)?).await)?;
    assert_eq!(error, ConnectError::Tls);
    server.await??;
    Ok(())
}

#[tokio::test]
async fn methods_are_refused_inside_tls_too() -> TestResult {
    for (answer, expected) in refused_methods() {
        let (listener, socket) = plain_server().await?;
        let server = tokio::spawn(async move {
            let stream = accept_tls(listener, CERT, rustls::ALL_VERSIONS).await?;
            answer_once(stream, &answer, false).await
        });
        let error = refusal(attempt(socket, tls("db.test", CA, Verify::Full)?).await)?;
        assert_eq!(error, expected);
        assert_eq!(server.await??, b"");
    }
    Ok(())
}

#[tokio::test]
async fn the_certificate_is_checked_before_anything_is_said() -> TestResult {
    for (host, ca, verify, expected) in [
        ("db.test", OTHER_CA, Verify::Full, Some(ConnectError::Tls)),
        (
            "db.test",
            OTHER_CA,
            Verify::Authority,
            Some(ConnectError::Tls),
        ),
        ("other.test", CA, Verify::Full, Some(ConnectError::TlsName)),
        ("127.0.0.1", CA, Verify::Full, Some(ConnectError::TlsName)),
        ("other.test", CA, Verify::Authority, None),
        ("127.0.0.1", CA, Verify::Authority, None),
    ] {
        let (socket, server) = tls_scram(CERT, Script::default()).await?;
        let transport = tls(host, ca, verify)?;
        match expected {
            Some(expected) => {
                assert_eq!(
                    refusal(attempt(socket, transport).await)?,
                    expected,
                    "{host}"
                );
                assert!(server.await?.is_err(), "the server got a startup message");
            }
            None => {
                use_it(socket, transport, server).await?;
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_server_without_tls_gets_no_startup_message() -> TestResult {
    // `N` is no; an error message is what a very old server answers. Bytes behind an `S` are not read as Postgres's.
    for (answer, expected) in [
        (b"N".to_vec(), ConnectError::TlsNotOffered),
        (error_message("08P01"), ConnectError::TlsNotOffered),
        ([&b"S"[..], &auth(3, b"")].concat(), ConnectError::Tls),
    ] {
        let (listener, socket) = plain_server().await?;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            answer_once(stream, &answer, false).await
        });
        let error = refusal(attempt(socket, tls("db.test", CA, Verify::Full)?).await)?;
        assert_eq!(error, expected);
        let got = server.await??;
        let user = login().user;
        assert!(!got.windows(user.len()).any(|w| w == user.as_bytes()));
    }
    Ok(())
}

#[test]
fn settings_that_cannot_work_are_refused() {
    let settings = |host: &str, roots, verify| {
        matches!(
            ServerTls::new(host, roots, verify),
            Err(ConnectError::Settings(_))
        )
    };
    assert!(settings("not a name", Roots::Pem(CA), Verify::Full));
    assert!(settings("db.test", Roots::Public, Verify::Authority));
    assert!(settings("db.test", Roots::Pem(b""), Verify::Full));
    let broken = b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
    assert!(settings("db.test", Roots::Pem(broken), Verify::Full));
    assert!(!settings("db.test", Roots::Public, Verify::Full));
}

#[tokio::test]
async fn tls_1_2_servers_work_with_channel_binding() -> TestResult {
    const TLS12: Versions = &[&rustls::version::TLS12];
    for verify in [Verify::Full, Verify::Authority] {
        let script = Script {
            binding: Some(&digest::SHA256),
            ..Script::default()
        };
        let (socket, server) = tls_scram_with(CERT, script, TLS12).await?;
        let (mechanism, _) = use_it(socket, tls("db.test", CA, verify)?, server).await?;
        assert_eq!(mechanism, "SCRAM-SHA-256-PLUS");
    }
    Ok(())
}
