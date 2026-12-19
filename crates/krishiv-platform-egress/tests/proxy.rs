// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The proxy over real sockets. Each test has a loopback address of its own, names that a fake resolver answers, and
//! public addresses that a fake dialer leads to a server of the test.

#![expect(clippy::unwrap_used, reason = "a poisoned lock fails the test")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krishiv_platform_egress::PROXY_PORT;
use krishiv_platform_egress::proxy::Proxy;
use krishiv_platform_egress::state_dir::{APPLIED, StateDir, WANTED};
use krishiv_platform_egress::wanted::{Applied, Attachment, Forward, Host, Policy, Wanted};
use krishiv_platform_outbound::{Dial, DialFuture, Resolve, ResolveFuture};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

const PUBLIC: &str = "93.184.216.34";
const HELLO: &[u8] = &[22, 3, 1, 0, 5, b'h', b'e', b'l', b'l', b'o'];
const SOON: Duration = Duration::from_secs(5);

/// The world outside: what names answer, where addresses lead, and what was dialed.
#[derive(Debug, Default)]
struct World {
    /// The answers of a name, one after the other; the last one stays.
    names: Mutex<HashMap<String, Vec<Vec<IpAddr>>>>,
    asked: Mutex<Vec<String>>,
    leads: Mutex<HashMap<SocketAddr, SocketAddr>>,
    dialed: Mutex<Vec<SocketAddr>>,
}

impl World {
    fn name(&self, name: &str, answers: &[&[&str]]) -> Outcome {
        let answers = answers
            .iter()
            .map(|answer| answer.iter().map(|a| a.parse()).collect())
            .collect::<Result<_, _>>()?;
        self.names.lock().unwrap().insert(name.to_owned(), answers);
        Ok(())
    }

    fn lead(&self, from: &str, to: SocketAddr) -> Outcome {
        self.leads.lock().unwrap().insert(from.parse()?, to);
        Ok(())
    }

    fn dialed(&self) -> Vec<String> {
        let dialed = self.dialed.lock().unwrap();
        dialed.iter().map(ToString::to_string).collect()
    }
}

#[derive(Debug, Clone)]
struct Net(Arc<World>);

impl Resolve for Net {
    fn resolve<'a>(&'a self, host: &'a str, port: u16) -> ResolveFuture<'a> {
        self.0.asked.lock().unwrap().push(host.to_owned());
        let mut names = self.0.names.lock().unwrap();
        let answer = names.get_mut(host).and_then(|answers| {
            if answers.len() > 1 {
                Some(answers.remove(0))
            } else {
                answers.first().cloned()
            }
        });
        Box::pin(async move {
            let answer = answer.ok_or(io::ErrorKind::NotFound)?;
            Ok(answer
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect())
        })
    }
}

impl Dial for Net {
    fn dial(&self, addr: SocketAddr) -> DialFuture<'_> {
        self.0.dialed.lock().unwrap().push(addr);
        let to = self.0.leads.lock().unwrap().get(&addr).copied();
        Box::pin(
            async move { TcpStream::connect(to.ok_or(io::ErrorKind::ConnectionRefused)?).await },
        )
    }
}

struct Fixture {
    world: Arc<World>,
    proxy: Proxy,
    wanted: Wanted,
    listen: IpAddr,
}

impl Fixture {
    /// A proxy with one sandbox, on the loopback address `listen`, that may reach `files.example` and
    /// `db.example:8443`.
    async fn new(listen: &str) -> Outcome<Self> {
        let world = Arc::new(World::default());
        world.name("files.example", &[&[PUBLIC]])?;
        world.name("db.example", &[&[PUBLIC]])?;
        let net = Net(Arc::clone(&world));
        let listen = listen.parse()?;
        let mut this = Self {
            world,
            proxy: Proxy::new(Arc::new(net.clone()), Arc::new(net)),
            wanted: Wanted {
                version: 1,
                closed: vec!["198.51.100.0/24".to_owned()],
                sandboxes: BTreeMap::from([("one".to_owned(), attachment(listen))]),
            },
            listen,
        };
        let applied = this.apply().await;
        assert_eq!(applied.failed, BTreeMap::new());
        assert_eq!(applied.open, BTreeSet::from(["one".to_owned()]));
        Ok(this)
    }

    async fn apply(&mut self) -> Applied {
        self.proxy.apply(&self.wanted).await
    }

    fn sandbox(&mut self) -> Outcome<&mut Attachment> {
        Ok(self.wanted.sandboxes.get_mut("one").ok_or("no sandbox")?)
    }

    async fn connect(&self) -> io::Result<TcpStream> {
        TcpStream::connect((self.listen, PROXY_PORT)).await
    }

    /// Asks for a tunnel and gives back the status line with the stream.
    async fn tunnel(&self, to: &str) -> Outcome<(String, TcpStream)> {
        let mut stream = self.connect().await?;
        let head = format!("CONNECT {to} HTTP/1.1\r\nHost: {to}\r\n\r\n");
        stream.write_all(head.as_bytes()).await?;
        let head = read_head(&mut stream).await?;
        Ok((status(&head), stream))
    }

    /// An open tunnel to an echo server, proved by its first bytes.
    async fn echoing(&self) -> Outcome<TcpStream> {
        self.world.lead("93.184.216.34:443", echo().await?)?;
        let (status, mut stream) = self.tunnel("files.example:443").await?;
        assert_eq!(status, "200");
        ping(&mut stream).await?;
        Ok(stream)
    }
}

fn attachment(listen: IpAddr) -> Attachment {
    let host = |name: &str, port| Host {
        name: name.to_owned(),
        port,
    };
    Attachment {
        listen,
        network: "127.0.0.0/8".to_owned(),
        policy: Policy::Hosts(BTreeSet::from([
            host("files.example", None),
            host("db.example", Some(8443)),
        ])),
        forwards: BTreeMap::new(),
    }
}

async fn ping(stream: &mut TcpStream) -> Outcome {
    stream.write_all(HELLO).await?;
    let mut back = vec![0; HELLO.len()];
    timeout(SOON, stream.read_exact(&mut back)).await??;
    assert_eq!(back, HELLO);
    Ok(())
}

/// Whether the other side has closed, with nothing left to read.
async fn is_closed(stream: &mut TcpStream) -> Outcome<bool> {
    let mut rest = Vec::new();
    Ok(match timeout(SOON, stream.read_to_end(&mut rest)).await? {
        Ok(_) => rest.is_empty(),
        Err(error) => error.kind() == io::ErrorKind::ConnectionReset,
    })
}

async fn read_head(stream: &mut TcpStream) -> Outcome<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(timeout(SOON, stream.read_u8()).await??);
    }
    Ok(String::from_utf8(head)?)
}

fn status(head: &str) -> String {
    head.split(' ').nth(1).unwrap_or_default().to_owned()
}

/// A server that sends back what it gets.
async fn echo() -> Outcome<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (mut from, mut to) = stream.split();
                let _ = tokio::io::copy(&mut from, &mut to).await;
            });
        }
    });
    Ok(address)
}

/// An HTTP server that answers every request with `answer`, and the heads it got.
async fn web(answer: &'static str) -> Outcome<(SocketAddr, Arc<Mutex<Vec<String>>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let heads = Arc::new(Mutex::new(Vec::new()));
    let got = Arc::clone(&heads);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            if let Ok(head) = read_head(&mut stream).await {
                got.lock().unwrap().push(head);
            }
            let _ = stream.write_all(answer.as_bytes()).await;
        }
    });
    Ok((address, heads))
}

#[tokio::test]
async fn a_listed_host_is_reached_through_a_tunnel() -> Outcome {
    let fixture = Fixture::new("127.31.0.1").await?;
    fixture.world.lead("93.184.216.34:8443", echo().await?)?;
    drop(fixture.echoing().await?);
    let (status, mut stream) = fixture.tunnel("DB.example:8443").await?;
    assert_eq!(status, "200");
    ping(&mut stream).await
}

#[tokio::test]
async fn what_is_not_listed_is_refused_before_it_is_resolved() -> Outcome {
    let fixture = Fixture::new("127.31.0.2").await?;
    for (to, expected) in [
        ("other.example:443", "403"),
        ("sub.files.example:443", "403"),
        ("files.example:22", "403"),
        ("files.example:8443", "403"),
        ("files.example:80", "403"),
        ("db.example:443", "403"),
        ("93.184.216.34:443", "403"),
        ("[::1]:443", "403"),
        ("2130706433:443", "403"),
        ("user@files.example:443", "400"),
    ] {
        let (status, _) = fixture.tunnel(to).await?;
        assert_eq!(status, expected, "{to}");
    }
    assert_eq!(*fixture.world.asked.lock().unwrap(), Vec::<String>::new());
    assert_eq!(fixture.world.dialed(), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_name_that_answers_with_a_closed_address_is_refused() -> Outcome {
    let fixture = Fixture::new("127.31.0.3").await?;
    for answer in [
        &["127.0.0.1"][..],
        &["10.0.0.5"],
        &["169.254.169.254"],
        &["::ffff:10.0.0.5"],
        // A public address of the cell.
        &["198.51.100.7"],
        // One bad address among good ones.
        &[PUBLIC, "192.168.1.1"],
    ] {
        fixture.world.name("files.example", &[answer])?;
        let (status, _) = fixture.tunnel("files.example:443").await?;
        assert_eq!(status, "403", "{answer:?}");
    }
    assert_eq!(fixture.world.dialed(), Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn a_name_that_rebinds_is_dialed_at_the_address_that_was_checked() -> Outcome {
    let fixture = Fixture::new("127.31.0.4").await?;
    fixture
        .world
        .name("files.example", &[&[PUBLIC], &["127.0.0.1"]])?;
    drop(fixture.echoing().await?);
    assert_eq!(*fixture.world.asked.lock().unwrap(), ["files.example"]);
    assert_eq!(fixture.world.dialed(), ["93.184.216.34:443"]);
    // The next request gets the second answer, and is refused.
    let (status, _) = fixture.tunnel("files.example:443").await?;
    assert_eq!(status, "403");
    assert_eq!(fixture.world.dialed(), ["93.184.216.34:443"]);
    Ok(())
}

#[tokio::test]
async fn a_tunnel_carries_tls_only() -> Outcome {
    let fixture = Fixture::new("127.31.0.5").await?;
    let host = TcpListener::bind("127.0.0.1:0").await?;
    fixture
        .world
        .lead("93.184.216.34:443", host.local_addr()?)?;
    let (status, mut stream) = fixture.tunnel("files.example:443").await?;
    assert_eq!(status, "200");
    stream.write_all(b"SSH-2.0-x\r\n").await?;
    assert!(is_closed(&mut stream).await?);
    let (mut host_side, _) = timeout(SOON, host.accept()).await??;
    assert!(is_closed(&mut host_side).await?, "nothing reached the host");
    Ok(())
}

#[tokio::test]
async fn a_plain_request_goes_to_the_host_of_its_address() -> Outcome {
    let fixture = Fixture::new("127.31.0.6").await?;
    let (address, heads) = web(
        "HTTP/1.1 200 OK\r\nConnection: x-hop\r\nX-Hop: 1\r\nX-Kept: 1\r\nContent-Length: 2\r\n\r\nok",
    )
    .await?;
    fixture.world.lead("93.184.216.34:80", address)?;
    let mut stream = fixture.connect().await?;
    for _ in 0..2 {
        stream
            .write_all(
                b"GET http://files.example/a?b=1 HTTP/1.1\r\nHost: other.example\r\nProxy-Authorization: Basic eA==\r\n\
                  Connection: X-Mine\r\nX-Mine: 1\r\nAccept: text/plain\r\n\r\n",
            )
            .await?;
        let head = read_head(&mut stream).await?.to_lowercase();
        assert_eq!(status(&head), "200");
        assert!(head.contains("x-kept"), "{head}");
        assert!(!head.contains("x-hop"), "{head}");
        let mut body = [0; 2];
        stream.read_exact(&mut body).await?;
        assert_eq!(&body, b"ok");
    }
    let heads = heads.lock().unwrap().clone();
    assert_eq!(heads.len(), 2);
    for head in heads {
        let head = head.to_lowercase();
        assert!(head.starts_with("get /a?b=1 http/1.1\r\n"), "{head}");
        assert!(head.contains("host: files.example\r\n"), "{head}");
        assert!(head.contains("accept: text/plain\r\n"), "{head}");
        for gone in ["other.example", "proxy-authorization", "x-mine"] {
            assert!(!head.contains(gone), "{gone} in {head}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_plain_request_follows_the_same_rules() -> Outcome {
    let fixture = Fixture::new("127.31.0.7").await?;
    for (to, expected) in [
        ("http://other.example/", "403"),
        ("http://files.example:443/", "403"),
        ("http://db.example:8443/", "403"),
        ("http://127.0.0.1/", "403"),
        ("https://files.example/", "400"),
        ("/", "400"),
        // Listed, but nothing answers there.
        ("http://files.example/", "502"),
    ] {
        let mut stream = fixture.connect().await?;
        let head = format!("GET {to} HTTP/1.1\r\nHost: files.example\r\n\r\n");
        stream.write_all(head.as_bytes()).await?;
        assert_eq!(status(&read_head(&mut stream).await?), expected, "{to}");
    }
    Ok(())
}

#[tokio::test]
async fn a_forward_leads_to_its_endpoint_and_nowhere_else() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.8").await?;
    // The endpoint is inside the cell, where no name of a policy leads.
    fixture.world.name("router", &[&["10.0.0.9"]])?;
    fixture.world.lead("10.0.0.9:15002", echo().await?)?;
    let forward = Forward {
        name: "connect".to_owned(),
        host: "router".to_owned(),
        port: 15002,
    };
    fixture.sandbox()?.forwards.insert(15002, forward.clone());
    assert_eq!(fixture.apply().await.open.len(), 1);
    let mut stream = TcpStream::connect((fixture.listen, 15002)).await?;
    ping(&mut stream).await?;
    assert_eq!(fixture.world.dialed(), ["10.0.0.9:15002"]);

    // The proxy's own port is none to give away.
    fixture.sandbox()?.forwards.insert(PROXY_PORT, forward);
    let applied = fixture.apply().await;
    assert!(applied.failed.contains_key("one"), "{applied:?}");
    Ok(())
}

#[tokio::test]
async fn a_caller_from_another_network_is_dropped() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.9").await?;
    fixture.sandbox()?.network = "172.30.0.0/24".to_owned();
    assert_eq!(fixture.apply().await.open.len(), 1);
    let mut stream = fixture.connect().await?;
    assert!(is_closed(&mut stream).await?);
    Ok(())
}

#[tokio::test]
async fn a_change_closes_only_the_connections_of_the_sandbox_it_is_for() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.10").await?;
    let mut stream = fixture.echoing().await?;

    // Another sandbox comes and goes.
    let other = attachment("127.31.0.11".parse()?);
    fixture.wanted.sandboxes.insert("two".to_owned(), other);
    assert_eq!(fixture.apply().await.open.len(), 2);
    fixture.wanted.sandboxes.remove("two");
    assert_eq!(fixture.apply().await.open.len(), 1);
    assert!(TcpStream::connect("127.31.0.11:3128").await.is_err());
    ping(&mut stream).await?;

    // Its own list changes: the old connection ends, the port is open again, the new list counts.
    fixture.sandbox()?.policy = Policy::Hosts(BTreeSet::new());
    assert_eq!(fixture.apply().await.open.len(), 1);
    assert!(is_closed(&mut stream).await?);
    let (status, _) = fixture.tunnel("files.example:443").await?;
    assert_eq!(status, "403");

    // It goes: nothing listens.
    fixture.wanted.sandboxes.clear();
    assert_eq!(fixture.apply().await.open.len(), 0);
    assert!(fixture.connect().await.is_err());
    Ok(())
}

#[tokio::test]
async fn new_closed_ranges_end_the_connections_made_before_them() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.12").await?;
    let mut stream = fixture.echoing().await?;
    fixture.wanted.closed.push("93.184.216.0/24".to_owned());
    assert_eq!(fixture.apply().await.open.len(), 1);
    assert!(is_closed(&mut stream).await?);
    let (status, _) = fixture.tunnel("files.example:443").await?;
    assert_eq!(status, "403");
    Ok(())
}

#[tokio::test]
async fn one_sandbox_cannot_take_every_connection() -> Outcome {
    let fixture = Fixture::new("127.31.0.13").await?;
    let mut held = Vec::new();
    for _ in 0..256 {
        held.push(fixture.connect().await?);
    }
    let mut one_more = fixture.connect().await?;
    assert!(is_closed(&mut one_more).await?);
    Ok(())
}

async fn applied(dir: &std::path::Path, version: u64) -> Outcome<Applied> {
    timeout(SOON, async {
        loop {
            if let Ok(text) = tokio::fs::read(dir.join(APPLIED)).await {
                let applied: Applied = serde_json::from_slice(&text)?;
                if applied.version == version {
                    return Ok(applied);
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await?
}

#[tokio::test]
async fn the_program_follows_the_file() -> Outcome {
    let dir = tempfile::tempdir()?;
    let net = Net(Arc::new(World::default()));
    let mut proxy = Proxy::new(Arc::new(net.clone()), Arc::new(net));
    let state = StateDir::new(dir.path().to_owned());
    let following = tokio::spawn(async move { state.follow(&mut proxy).await });

    let listen = "127.31.0.14".parse()?;
    let mut wanted = Wanted {
        version: 7,
        closed: Vec::new(),
        sandboxes: BTreeMap::from([("one".to_owned(), attachment(listen))]),
    };
    let write = |text: Vec<u8>| tokio::fs::write(dir.path().join(WANTED), text);
    write(serde_json::to_vec(&wanted)?).await?;
    assert_eq!(applied(dir.path(), 7).await?.open.len(), 1);

    // Half a file changes nothing.
    write(b"{\"version\":8,\"closed\":[".to_vec()).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(TcpStream::connect((listen, PROXY_PORT)).await?);
    assert_eq!(applied(dir.path(), 7).await?.open.len(), 1);

    // A port that is taken is tried again, until it is free.
    let taken = TcpListener::bind("127.31.0.15:3128").await?;
    let other = attachment("127.31.0.15".parse()?);
    wanted.sandboxes.insert("two".to_owned(), other);
    wanted.version = 9;
    write(serde_json::to_vec(&wanted)?).await?;
    let answer = applied(dir.path(), 9).await?;
    assert!(answer.failed.contains_key("two"), "{answer:?}");
    drop(taken);
    timeout(SOON, async {
        while !applied(dir.path(), 9).await?.failed.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Outcome::Ok(())
    })
    .await??;
    following.abort();
    Ok(())
}
