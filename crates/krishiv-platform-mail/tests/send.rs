// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The exchange against a mail server that does what each test says: TLS and STARTTLS, what is refused, what is never
//! sent in clear text, and that every wait ends.

use std::collections::HashMap;
use std::error::Error;
use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use krishiv_platform_mail::{Encryption, Failure, Mail, Reason, Sender, Server, Trust};
use krishiv_platform_outbound::{Dial, DialFuture, Resolve, ResolveFuture, Rules};
use krishiv_platform_types::Secret;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

type TestResult = Result<(), Box<dyn Error>>;

const CA: &[u8] = include_bytes!("data/ca.der");
const CERT: &[u8] = include_bytes!("data/server.der");
const KEY: &[u8] = include_bytes!("data/server.key.der");
const PASSWORD: &str = "pass-word-1";
const LINK: &str = "https://krishiv.example/accept#code-1";

/// What the server does out of the ordinary.
#[derive(Debug, Clone, Default)]
struct Script {
    /// TLS from the first byte.
    tls: bool,
    /// STARTTLS is not offered.
    no_starttls: bool,
    /// Sent in clear text in one write with the STARTTLS reply.
    injected: &'static str,
    /// The reply to a line that starts with the key, in place of the usual one; an empty one is no reply at all.
    replies: HashMap<&'static str, &'static str>,
}

/// What the server saw: each line, marked with whether it came over TLS.
type Seen = Arc<Mutex<Vec<(bool, String)>>>;

#[derive(Debug)]
struct Names(HashMap<&'static str, Vec<SocketAddr>>);

impl Resolve for Names {
    fn resolve<'a>(&'a self, host: &'a str, _port: u16) -> ResolveFuture<'a> {
        let answer = self.0.get(host).cloned();
        Box::pin(async move { answer.ok_or_else(|| io::Error::other("no such name")) })
    }
}

/// Reaches the local server whatever the judged address, and counts the calls.
#[derive(Debug)]
struct Local(SocketAddr, Arc<Mutex<Vec<SocketAddr>>>);

impl Dial for Local {
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_> {
        self.1
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(addr);
        Box::pin(TcpStream::connect(self.0))
    }
}

struct Stand {
    sender: Sender,
    seen: Seen,
    dialed: Arc<Mutex<Vec<SocketAddr>>>,
}

impl Stand {
    fn seen(&self) -> Vec<(bool, String)> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn dialed(&self) -> usize {
        self.dialed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// Whether the server saw `text`, in any line.
    fn saw(&self, text: &str) -> bool {
        self.seen().iter().any(|(_, line)| line.contains(text))
    }

    /// Whether the client said goodbye: a `QUIT` after the dot that ends the message, not one in the mail's text.
    fn left(&self) -> bool {
        let seen = self.seen();
        let end = seen.iter().position(|(_, line)| line.trim_end() == ".");
        end.is_some_and(|end| {
            seen[end..]
                .iter()
                .any(|(_, line)| line.trim_end() == "QUIT")
        })
    }

    /// Waits for the goodbye, which is said after the sender has answered.
    async fn goodbye(&self) -> TestResult {
        tokio::time::timeout(Duration::from_secs(20), async {
            while !self.left() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        Ok(())
    }
}

/// Talks to one client until it leaves; `true` when the client asked for STARTTLS.
async fn talk<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    script: &Script,
    seen: &Seen,
    secure: bool,
    greet: bool,
) -> io::Result<bool> {
    let mut stream = BufReader::new(stream);
    if greet {
        let greeting = script.replies.get("greeting").copied();
        stream
            .write_all(greeting.unwrap_or("220 mail.test\r\n").as_bytes())
            .await?;
    }
    let mut in_data = false;
    loop {
        let mut line = String::new();
        if stream.read_line(&mut line).await? == 0 {
            return Ok(false);
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((secure, line.clone()));
        if in_data && line != "." {
            continue;
        }
        let key = if in_data {
            "."
        } else {
            line.split([' ', ':']).next().unwrap_or("")
        };
        let ehlo = if secure || script.no_starttls {
            "250-mail.test\r\n250 AUTH PLAIN LOGIN\r\n"
        } else {
            "250-mail.test\r\n250-STARTTLS\r\n250 AUTH PLAIN LOGIN\r\n"
        };
        let usual = match key {
            "EHLO" => ehlo,
            "STARTTLS" => "220 go on\r\n",
            "AUTH" => "235 welcome\r\n",
            "DATA" => "354 write\r\n",
            "QUIT" => "221 bye\r\n",
            _ => "250 fine\r\n",
        };
        let reply = script.replies.get(key).copied().unwrap_or(usual);
        in_data = !in_data && key == "DATA" && reply.starts_with("354");
        if key == "STARTTLS" && reply == usual {
            stream
                .write_all(format!("{reply}{}", script.injected).as_bytes())
                .await?;
            return Ok(true);
        }
        stream.write_all(reply.as_bytes()).await?;
    }
}

async fn serve(tcp: TcpStream, script: Script, seen: Seen, tls: TlsAcceptor) -> io::Result<()> {
    let mut tcp = tcp;
    if script.tls {
        let mut stream = tls.accept(tcp).await?;
        talk(&mut stream, &script, &seen, true, true).await?;
    } else if talk(&mut tcp, &script, &seen, false, true).await? {
        let mut stream = tls.accept(tcp).await?;
        talk(&mut stream, &script, &seen, true, false).await?;
    }
    Ok(())
}

async fn stand(script: Script) -> Result<Stand, Box<dyn Error>> {
    stand_with(script, Trust::Only(CA.to_vec())).await
}

async fn stand_with(script: Script, trust: Trust) -> Result<Stand, Box<dyn Error>> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(
            vec![CertificateDer::from(CERT.to_vec())],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(KEY.to_vec())),
        )?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let seen = Seen::default();
    let log = Arc::clone(&seen);
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::spawn(serve(
                tcp,
                script.clone(),
                Arc::clone(&log),
                acceptor.clone(),
            ));
        }
    });
    let public: SocketAddr = "93.184.216.34:465".parse()?;
    let inward: SocketAddr = "10.0.0.8:465".parse()?;
    let names = Names(HashMap::from([
        ("idp.test", vec![public]),
        ("other.test", vec![public]),
        ("relay.corp", vec![inward]),
        ("moved.corp", vec![public]),
        ("inward.test", vec![inward]),
        ("mixed.test", vec![public, inward]),
        ("empty.test", Vec::new()),
    ]));
    let mut rules = Rules::default();
    rules
        .egress
        .allow_private_hosts
        .extend(["relay.corp".to_owned(), "moved.corp".to_owned()]);
    let dialed = Arc::default();
    let sender = Sender::with_parts(
        rules,
        Arc::new(names),
        Arc::new(Local(addr, Arc::clone(&dialed))),
        trust,
        Duration::from_secs(2),
    );
    Ok(Stand {
        sender,
        seen,
        dialed,
    })
}

fn server(encryption: Encryption) -> Server {
    Server {
        host: "idp.test".to_owned(),
        port: 587,
        encryption,
        login: Some(("robot".to_owned(), Secret::new(PASSWORD))),
        from_address: "data@sender.example".to_owned(),
        from_name: "Data team".to_owned(),
    }
}

fn mail() -> Mail {
    Mail {
        to: "ana@example.com".to_owned(),
        subject: "Join Example".to_owned(),
        text: format!("Open {LINK}\n.\nQUIT\n"),
        html: format!("<p>{LINK}</p>"),
    }
}

fn reply(key: &'static str, reply: &'static str) -> Script {
    Script {
        replies: HashMap::from([(key, reply)]),
        ..Script::default()
    }
}

#[tokio::test]
async fn a_mail_goes_over_tls_and_over_starttls() -> TestResult {
    for (encryption, tls) in [(Encryption::Tls, true), (Encryption::Starttls, false)] {
        let stand = stand(Script {
            tls,
            ..Script::default()
        })
        .await?;
        stand.sender.send(&server(encryption), &mail()).await?;
        assert!(stand.saw("MAIL FROM:<data@sender.example>"));
        assert!(stand.saw("RCPT TO:<ana@example.com>"));
        assert!(stand.saw("Subject: Join Example"));
        // A line with one dot in the text does not end the message.
        assert!(stand.saw(".."));
        stand.goodbye().await?;
        let clear: Vec<_> = stand.seen().into_iter().filter(|(tls, _)| !tls).collect();
        let clear: Vec<_> = clear.iter().map(|(_, line)| line.as_str()).collect();
        let expected: &[&str] = if tls {
            &[]
        } else {
            &["EHLO sender.example", "STARTTLS"]
        };
        assert_eq!(clear, expected);
    }
    Ok(())
}

#[tokio::test]
async fn nothing_is_sent_in_clear_text_when_starttls_fails() -> TestResult {
    let scripts = [
        (
            Script {
                no_starttls: true,
                ..Script::default()
            },
            None,
        ),
        (reply("STARTTLS", "454 not now\r\n"), Some(454)),
        (
            Script {
                injected: "250 AUTH PLAIN\r\n",
                ..Script::default()
            },
            None,
        ),
    ];
    for (script, code) in scripts {
        let stand = stand(script.clone()).await?;
        let sent = stand
            .sender
            .send(&server(Encryption::Starttls), &mail())
            .await;
        let failure = sent.err().map(|f| (f.reason, f.code));
        assert_eq!(failure, Some((Reason::Tls, code)), "{script:?}");
        assert!(!stand.saw("AUTH") && !stand.saw("MAIL"), "{script:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_certificate_must_be_trusted_and_name_the_host() -> TestResult {
    for (encryption, tls) in [(Encryption::Tls, true), (Encryption::Starttls, false)] {
        let script = Script {
            tls,
            ..Script::default()
        };
        let untrusted = stand_with(script.clone(), Trust::Public).await?;
        let other_name = stand(script).await?;
        for (stand, host) in [(untrusted, "idp.test"), (other_name, "other.test")] {
            let server = Server {
                host: host.to_owned(),
                ..server(encryption)
            };
            let sent = stand.sender.send(&server, &mail()).await;
            assert_eq!(sent, Err(Reason::Tls.into()), "{host} {encryption:?}");
            assert!(!stand.saw("AUTH") && !stand.saw("MAIL"));
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_address_that_is_not_public_is_never_dialed() -> TestResult {
    let stand = stand(Script::default()).await?;
    for (host, reason) in [
        ("inward.test", Reason::AddressRefused),
        ("mixed.test", Reason::AddressRefused),
        ("127.0.0.1", Reason::AddressRefused),
        ("169.254.169.254", Reason::AddressRefused),
        ("[::1]", Reason::AddressRefused),
        ("empty.test", Reason::Unresolved),
        ("absent.test", Reason::Unresolved),
        ("a b", Reason::Settings),
    ] {
        let server = Server {
            host: host.to_owned(),
            ..server(Encryption::Starttls)
        };
        let sent = stand.sender.send(&server, &mail()).await;
        assert_eq!(sent, Err(reason.into()), "{host}");
    }
    let server = Server {
        port: 22,
        ..server(Encryption::Starttls)
    };
    let sent = stand.sender.send(&server, &mail()).await;
    assert_eq!(sent, Err(Reason::Settings.into()));
    assert_eq!(stand.dialed(), 0);
    Ok(())
}

#[tokio::test]
async fn clear_text_is_only_for_a_named_host_without_a_password() -> TestResult {
    let stand = stand(Script::default()).await?;
    let relay = Server {
        host: "relay.corp".to_owned(),
        login: None,
        ..server(Encryption::None)
    };
    stand.sender.send(&relay, &mail()).await?;
    assert!(stand.saw("MAIL FROM") && !stand.saw("AUTH"));
    let with_password = Server {
        login: server(Encryption::None).login,
        ..relay.clone()
    };
    // Named by the operator, but its name leads to a public address now.
    let moved = Server {
        host: "moved.corp".to_owned(),
        ..relay.clone()
    };
    let sent = stand.sender.send(&moved, &mail()).await;
    assert_eq!(sent, Err(Reason::AddressRefused.into()));
    let public = Server {
        host: "idp.test".to_owned(),
        ..relay
    };
    for refused in [with_password, public] {
        let sent = stand.sender.send(&refused, &mail()).await;
        assert_eq!(sent, Err(Reason::Settings.into()));
    }
    assert_eq!(stand.dialed(), 1);
    Ok(())
}

#[tokio::test]
async fn each_refusal_names_its_step_and_number_and_no_server_text() -> TestResult {
    for (key, text, reason, code) in [
        (
            "greeting",
            "554 pass-word-1\r\n",
            Reason::Protocol,
            Some(554),
        ),
        ("AUTH", "535 pass-word-1\r\n", Reason::SignIn, Some(535)),
        (
            "MAIL",
            "550 pass-word-1\r\n",
            Reason::SenderRefused,
            Some(550),
        ),
        (
            "RCPT",
            "550 pass-word-1\r\n",
            Reason::RecipientRefused,
            Some(550),
        ),
        ("RCPT", "451 later\r\n", Reason::RecipientRefused, Some(451)),
        ("DATA", "554 no\r\n", Reason::MessageRefused, Some(554)),
        (".", "552 too big\r\n", Reason::MessageRefused, Some(552)),
        // Positive, but the answer to something else: the message must not follow.
        ("DATA", "250 fine\r\n", Reason::Protocol, None),
        ("RCPT", "354 write\r\n", Reason::Protocol, None),
        ("AUTH", "what\r\n", Reason::Protocol, None),
    ] {
        let stand = stand(reply(key, text)).await?;
        let sent = stand
            .sender
            .send(&server(Encryption::Starttls), &mail())
            .await;
        let failure = Failure {
            reason,
            code,
            maybe_taken: false,
        };
        assert_eq!(sent, Err(failure), "{key} {text}");
        assert!(!format!("{failure} {failure:?}").contains(PASSWORD));
        assert_eq!(stand.saw("Subject:"), key == ".", "{key}");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_says_nothing_is_a_timeout_and_a_silent_goodbye_is_not() -> TestResult {
    for key in ["greeting", "EHLO", "MAIL", "."] {
        let stand = stand(reply(key, "")).await?;
        let sent = stand
            .sender
            .send(&server(Encryption::Starttls), &mail())
            .await;
        let failure = Failure {
            reason: Reason::Timeout,
            code: None,
            // Only a server that has the message may still deliver it.
            maybe_taken: key == ".",
        };
        assert_eq!(sent, Err(failure), "{key}");
    }
    let stand = stand(reply("QUIT", "")).await?;
    stand
        .sender
        .send(&server(Encryption::Starttls), &mail())
        .await?;
    Ok(())
}

/// A caller's own time limit never ends in the goodbye: a server that is silent there has the message.
#[tokio::test]
async fn no_caller_waits_for_the_goodbye() -> TestResult {
    let stand = stand(reply("QUIT", "")).await?;
    let sender = stand.sender.clone().with_goodbye(Duration::from_secs(600));
    let to = server(Encryption::Starttls);
    tokio::time::timeout(Duration::from_secs(60), sender.send(&to, &mail())).await??;
    stand.goodbye().await
}
