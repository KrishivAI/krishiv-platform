// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The proxy over real sockets. Each test has a loopback address of its own, names that a fake resolver answers, and
//! public addresses that a fake dialer leads to a server of the test.

#![expect(clippy::unwrap_used, reason = "a poisoned lock fails the test")]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::error::Error;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use krishiv_platform_egress::PROXY_PORT;
use krishiv_platform_egress::proxy::Proxy;
use krishiv_platform_egress::state_dir::{APPLIED, StateDir, WANTED};
use krishiv_platform_egress::wanted::{Applied, Attachment, Forward, Host, Policy, Wanted};
use krishiv_platform_outbound::{Dial, DialFuture, Resolve, ResolveFuture};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use tokio::time::timeout;

type Outcome<T = ()> = Result<T, Box<dyn Error>>;

const RUN: &str = "this-run";
/// A name whose lookup never ends.
const STUCK: &str = "stuck.example";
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
        if host == STUCK {
            return Box::pin(std::future::pending());
        }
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
                run: RUN.to_owned(),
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
        // Where the tests connect from.
        sandbox: IpAddr::V4(Ipv4Addr::LOCALHOST),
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

/// The network's gateway is the host, and other containers may join the network: only the sandbox itself is served.
#[tokio::test]
async fn only_the_sandboxs_own_address_is_served() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.9").await?;
    let forward = Forward {
        name: "connect".to_owned(),
        host: "router".to_owned(),
        port: 15002,
    };
    fixture.sandbox()?.forwards.insert(15002, forward);
    assert_eq!(fixture.apply().await.open.len(), 1);
    for port in [PROXY_PORT, 15002] {
        for neighbour in ["127.0.0.2:0", "127.31.0.9:0"] {
            let socket = TcpSocket::new_v4()?;
            socket.bind(neighbour.parse()?)?;
            let mut stream = socket.connect((fixture.listen, port).into()).await?;
            assert!(is_closed(&mut stream).await?, "{neighbour} at {port}");
        }
    }
    assert_eq!(fixture.world.dialed(), [""; 0]);
    fixture.echoing().await?;

    // The proxy's own address is no sandbox's.
    fixture.sandbox()?.sandbox = "127.31.0.9".parse()?;
    let applied = fixture.apply().await;
    assert!(applied.failed.contains_key("one"), "{applied:?}");
    Ok(())
}

#[tokio::test]
async fn a_sandbox_on_the_address_of_an_ended_one_gets_nothing_of_it() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.18").await?;
    let mut old = fixture.echoing().await?;
    let dialed = fixture.world.dialed().len();

    // In one step the first goes and the second has both its addresses, with a list of its own.
    let mut second = fixture.wanted.sandboxes.remove("one").ok_or("none")?;
    second.policy = Policy::Hosts(BTreeSet::from([Host {
        name: "other.example".to_owned(),
        port: None,
    }]));
    fixture.wanted.sandboxes.insert("two".to_owned(), second);
    let applied = fixture.apply().await;
    assert_eq!(applied.open, BTreeSet::from(["two".to_owned()]));

    assert!(is_closed(&mut old).await?);
    for to in ["files.example:443", "db.example:8443"] {
        assert_eq!(fixture.tunnel(to).await?.0, "403", "{to}");
    }
    assert_eq!(fixture.world.dialed().len(), dialed);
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

#[tokio::test]
async fn one_sandbox_cannot_take_every_lookup() -> Outcome {
    let mut fixture = Fixture::new("127.31.0.19").await?;
    fixture.sandbox()?.policy = Policy::Hosts(BTreeSet::from([Host {
        name: STUCK.to_owned(),
        port: None,
    }]));
    let other: IpAddr = "127.31.0.20".parse()?;
    fixture
        .wanted
        .sandboxes
        .insert("two".to_owned(), attachment(other));
    assert_eq!(fixture.apply().await.open.len(), 2);

    // The second round comes after the connections of the first are gone: their lookups still run.
    for _ in 0..2 {
        let mut held = Vec::new();
        for _ in 0..20 {
            let mut stream = fixture.connect().await?;
            let head = format!("CONNECT {STUCK}:443 HTTP/1.1\r\nHost: {STUCK}\r\n\r\n");
            stream.write_all(head.as_bytes()).await?;
            held.push(stream);
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let stuck = fixture.world.asked.lock().unwrap().clone();
        assert_eq!(stuck.iter().filter(|name| *name == STUCK).count(), 8);
    }

    // Another sandbox's lookups have places of their own.
    fixture.world.lead("93.184.216.34:443", echo().await?)?;
    fixture.listen = other;
    assert_eq!(fixture.tunnel("files.example:443").await?.0, "200");
    Ok(())
}

#[test]
fn stuck_lookups_of_many_sandboxes_leave_room_and_do_not_delay_the_end() -> Outcome {
    let runtime = krishiv_platform_egress::runtime()?;
    // What 70 sandboxes can hold; a runtime has 512 such threads when nobody says otherwise.
    let (release, stuck) = std::sync::mpsc::channel::<()>();
    let stuck = Arc::new(Mutex::new(stuck));
    for _ in 0..70 * 8 {
        let stuck = Arc::clone(&stuck);
        runtime.spawn_blocking(move || stuck.lock().map(|end| end.recv()).is_ok());
    }
    let another = runtime.spawn_blocking(|| "found");
    let found = runtime.block_on(async { timeout(SOON, another).await })??;
    assert_eq!(found, "found");

    let begin = std::time::Instant::now();
    runtime.shutdown_background();
    assert!(begin.elapsed() < Duration::from_secs(1));
    drop(release);
    Ok(())
}

async fn applied(dir: &std::path::Path, version: u64) -> Outcome<Applied> {
    timeout(SOON, async {
        loop {
            if let Ok(text) = std::fs::read(dir.join(APPLIED)) {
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

/// A directory and a proxy that follows it.
struct Following {
    dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
    wanted: Wanted,
    listen: IpAddr,
}

impl Following {
    /// `before` is the file that is there at the start.
    async fn new(listen: &str, before: Option<&Wanted>) -> Outcome<Self> {
        let dir = tempfile::tempdir()?;
        if let Some(before) = before {
            std::fs::write(dir.path().join(WANTED), serde_json::to_vec(before)?)?;
        }
        let net = Net(Arc::new(World::default()));
        let mut proxy = Proxy::new(Arc::new(net.clone()), Arc::new(net));
        let state = StateDir::new(dir.path().to_owned());
        let task = tokio::spawn(async move { state.follow(&mut proxy, RUN).await });
        let listen = listen.parse()?;
        let this = Self {
            dir,
            task,
            wanted: wanted(7, listen),
            listen,
        };
        let first = applied(this.dir.path(), 0).await?;
        assert_eq!((first.run.as_str(), first.open.len()), (RUN, 0));
        Ok(this)
    }

    fn write(&self, text: &[u8]) -> io::Result<()> {
        std::fs::write(self.dir.path().join(WANTED), text)
    }

    /// Puts `self.wanted` in place and waits until it is open.
    async fn open(&self) -> Outcome {
        self.write(&serde_json::to_vec(&self.wanted)?)?;
        timeout(SOON, async {
            while applied(self.dir.path(), self.wanted.version)
                .await?
                .open
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Outcome::Ok(())
        })
        .await??;
        drop(TcpStream::connect((self.listen, PROXY_PORT)).await?);
        Ok(())
    }

    /// Waits until nothing listens and the answer says so.
    async fn shut(&self) -> Outcome {
        timeout(SOON, async {
            while !applied(self.dir.path(), self.wanted.version)
                .await?
                .open
                .is_empty()
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Outcome::Ok(())
        })
        .await??;
        assert!(TcpStream::connect((self.listen, PROXY_PORT)).await.is_err());
        Ok(())
    }
}

impl Drop for Following {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn wanted(version: u64, listen: IpAddr) -> Wanted {
    Wanted {
        run: RUN.to_owned(),
        version,
        closed: Vec::new(),
        sandboxes: BTreeMap::from([("one".to_owned(), attachment(listen))]),
    }
}

#[tokio::test]
async fn the_program_follows_the_file() -> Outcome {
    let mut following = Following::new("127.31.0.14", None).await?;
    following.open().await?;

    // Half a file is one that is being replaced: for a moment it changes nothing.
    following.write(b"{\"run\":\"this-run\",\"version\":8,")?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(TcpStream::connect((following.listen, PROXY_PORT)).await?);

    // A port that is taken is tried again, until it is free.
    let dir = following.dir.path().to_owned();
    let taken = TcpListener::bind("127.31.0.15:3128").await?;
    let other = attachment("127.31.0.15".parse()?);
    following.wanted.sandboxes.insert("two".to_owned(), other);
    following.wanted.version = 9;
    following.open().await?;
    let answer = applied(&dir, 9).await?;
    assert!(answer.failed.contains_key("two"), "{answer:?}");
    drop(taken);
    timeout(SOON, async {
        while !applied(&dir, 9).await?.failed.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Outcome::Ok(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn without_a_current_file_everything_is_closed() -> Outcome {
    let mut following = Following::new("127.31.0.16", None).await?;
    let path = following.dir.path().join(WANTED);
    let mut other_run = following.wanted.clone();
    other_run.run = "an-earlier-run".to_owned();
    other_run.version = 100;
    let older = wanted(3, following.listen);
    let wrong: [(&str, Option<Vec<u8>>); 5] = [
        ("missing", None),
        ("half", Some(b"{\"run\":".to_vec())),
        ("not understood", Some(b"{\"run\":1}".to_vec())),
        ("another run's", Some(serde_json::to_vec(&other_run)?)),
        ("older", Some(serde_json::to_vec(&older)?)),
    ];
    for (what, text) in wrong {
        following
            .open()
            .await
            .map_err(|e| format!("before {what}: {e}"))?;
        let mut held = TcpStream::connect((following.listen, PROXY_PORT)).await?;
        match text {
            Some(text) => following.write(&text)?,
            None => std::fs::remove_file(&path)?,
        }
        following.shut().await.map_err(|e| format!("{what}: {e}"))?;
        assert!(is_closed(&mut held).await?, "{what}");
        // The same file again is current again, and so is a newer one.
        following
            .open()
            .await
            .map_err(|e| format!("after {what}: {e}"))?;
        following.wanted.version += 1;
    }
    Ok(())
}

#[tokio::test]
async fn a_start_takes_nothing_from_the_file_of_an_earlier_run() -> Outcome {
    let listen = "127.31.0.17".parse()?;
    let mut before = wanted(41, listen);
    before.run = "an-earlier-run".to_owned();
    let following = Following::new("127.31.0.17", Some(&before)).await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(TcpStream::connect((listen, PROXY_PORT)).await.is_err());
    // Written for this run, it opens.
    following.open().await
}

#[test]
fn the_program_does_not_start_on_kubernetes() -> Outcome {
    let dir = tempfile::tempdir()?;
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_krishiv-egress-proxy"))
        .arg("--state")
        .arg(dir.path())
        .env("KUBERNETES_SERVICE_HOST", "10.96.0.1")
        .output()?;
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8(output.stderr)?;
    assert!(text.contains("does not run on Kubernetes"), "{text}");
    assert!(!dir.path().join(APPLIED).exists());
    Ok(())
}
