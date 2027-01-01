// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Benchmarks of the router's per-connection path (router.md section 2): the ClientHello reader on the first bytes
//! of every connection, the table lookup that follows it, and the table load from a snapshot (start and every
//! reconnect of the stream). Run with `cargo bench -p krishiv-router`; CI measures them with CodSpeed.

#![expect(
    clippy::expect_used,
    reason = "benchmarks: a fixture that does not build is the benchmark failing"
)]

use divan::{Bencher, black_box};
use krishiv_router::hello::{self, Hello};
use krishiv_router::table::{AllowlistRef, Freshness, Row, Snapshot, State, Table, Target, Wake};

fn main() {
    divan::main();
}

/// The names in the benchmark table, as the hello reader gives them.
const ROWS: usize = 2_000;

fn u16be(n: usize) -> [u8; 2] {
    u16::try_from(n).expect("short").to_be_bytes()
}

fn ext(kind: u16, data: &[u8]) -> Vec<u8> {
    let mut v = kind.to_be_bytes().to_vec();
    v.extend_from_slice(&u16be(data.len()));
    v.extend_from_slice(data);
    v
}

fn sni(name: &[u8]) -> Vec<u8> {
    let mut list = vec![0];
    list.extend_from_slice(&u16be(name.len()));
    list.extend_from_slice(name);
    let mut data = u16be(list.len()).to_vec();
    data.extend_from_slice(&list);
    ext(0, &data)
}

/// A ClientHello body: version, random, a 32-byte session id, `suites` cipher suites, no compression, `exts`.
fn body(suites: usize, exts: &[u8]) -> Vec<u8> {
    let mut b = vec![3, 3];
    b.extend_from_slice(&[7; 32]);
    b.push(32);
    b.extend_from_slice(&[9; 32]);
    b.extend_from_slice(&u16be(suites * 2));
    for k in 0..suites {
        b.extend_from_slice(&u16be(0x1301 + k));
    }
    b.extend_from_slice(&[1, 0]);
    b.extend_from_slice(&u16be(exts.len()));
    b.extend_from_slice(exts);
    b
}

fn handshake(body: &[u8]) -> Vec<u8> {
    let n = u32::try_from(body.len()).expect("short").to_be_bytes();
    let mut h = vec![1, n[1], n[2], n[3]];
    h.extend_from_slice(body);
    h
}

/// The handshake message in TLS records of at most `chunk` bytes each.
fn records(msg: &[u8], chunk: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for part in msg.chunks(chunk) {
        out.extend_from_slice(&[22, 3, 1]);
        out.extend_from_slice(&u16be(part.len()));
        out.extend_from_slice(part);
    }
    out
}

/// A minimal hello, as a driver or `openssl s_client` sends: three extensions, the name in the middle.
fn small_hello(name: &[u8]) -> Vec<u8> {
    let mut exts = ext(10, &[0, 2, 0, 29]);
    exts.extend(sni(name));
    exts.extend(ext(16, &[0, 3, 2, b'h', b'2']));
    handshake(&body(3, &exts))
}

/// A hello shaped like a current browser's (about 1.9 KiB): GREASE, 16 suites, a post-quantum key share
/// (X25519MLKEM768, 1,216 bytes, plus X25519), an outer ECH extension, and the name after a dozen others.
fn browser_hello(name: &[u8]) -> Vec<u8> {
    let mut key_share = Vec::new();
    for (group, len) in [(0x0a0a_usize, 1), (0x11ec, 1216), (0x001d, 32)] {
        key_share.extend_from_slice(&u16be(group));
        key_share.extend_from_slice(&u16be(len));
        key_share.extend(std::iter::repeat_n(0x5a, len));
    }
    let mut key_share_data = u16be(key_share.len()).to_vec();
    key_share_data.extend(key_share);
    let exts = [
        ext(0x0a0a, &[]),
        ext(23, &[]),
        ext(0xff01, &[0]),
        ext(10, &[0, 10, 0x0a, 0x0a, 0x11, 0xec, 0, 29, 0, 23, 0, 24]),
        ext(11, &[1, 0]),
        ext(35, &[]),
        ext(
            16,
            &[
                0, 12, 2, b'h', b'2', 8, b'h', b't', b't', b'p', b'/', b'1', b'.', b'1',
            ],
        ),
        ext(5, &[1, 0, 0, 0, 0]),
        ext(13, &[0, 16, 4, 3, 8, 4, 4, 1, 5, 3, 8, 5, 5, 1, 8, 6, 6, 1]),
        ext(18, &[]),
        ext(51, &key_share_data),
        ext(45, &[1, 1]),
        sni(name),
        ext(43, &[6, 0x1a, 0x1a, 3, 4, 3, 3]),
        ext(27, &[2, 0, 2]),
        ext(17513, &[0, 3, 2, b'h', b'2']),
        ext(0xfe0d, &[0x5b; 218]),
        ext(0x1a1a, &[0]),
    ]
    .concat();
    handshake(&body(16, &exts))
}

fn name_of(k: usize) -> String {
    format!("c-{k:05}.ws-acme.eu-1.krishiv.cloud")
}

fn row(k: usize) -> Row {
    let name = name_of(k);
    Row {
        org_id: format!("org_{k:026}"),
        workspace_id: format!("wsp_{k:026}"),
        compute_id: format!("cmp_{k:026}"),
        state: if k.is_multiple_of(4) {
            State::Stopped
        } else {
            State::Running
        },
        start_refusal: None,
        wake: Wake::OnConnect,
        targets: (0..2)
            .map(|m| Target {
                member_id: format!("mem_{k:024}{m:02}"),
                address: format!("10.{}.{}.{m}", k / 256 % 256, k % 256),
                port: 15002,
                weight: 1,
                accepts_new: m == 1,
                proxy_protocol: true,
            })
            .collect(),
        allowlist_ref: k.is_multiple_of(8).then(|| AllowlistRef {
            id: format!("alw_{k:026}"),
            version: 3,
            mode: krishiv_router::table::AllowlistMode::Allowlist,
            cidrs: ["198.51.100.0/24", "2001:db8::/32"].into_iter().collect(),
        }),
        version: 1 + u64::try_from(k).expect("small"),
        name,
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        version: 1 + u64::try_from(ROWS).expect("small"),
        rows: (0..ROWS).map(row).collect(),
    }
}

fn expect_name(h: &Hello) {
    assert!(matches!(h, Hello::Name(_)), "the hello did not read: {h:?}");
}

/// `hello::read` on the first bytes of a connection.
mod client_hello {
    use super::{Bencher, black_box, browser_hello, expect_name, hello, records, small_hello};

    const NAME: &[u8] = b"c-01242.ws-acme.eu-1.krishiv.cloud";

    #[divan::bench]
    fn small(bencher: Bencher<'_, '_>) {
        let bytes = records(&small_hello(NAME), 1 << 14);
        expect_name(&hello::read(&bytes));
        bencher.bench(|| hello::read(black_box(&bytes)));
    }

    #[divan::bench]
    fn browser(bencher: Bencher<'_, '_>) {
        let bytes = records(&browser_hello(NAME), 1 << 14);
        expect_name(&hello::read(&bytes));
        bencher.bench(|| hello::read(black_box(&bytes)));
    }

    /// The browser hello split in 256-byte records: the reader joins the fragments first.
    #[divan::bench]
    fn browser_fragmented(bencher: Bencher<'_, '_>) {
        let bytes = records(&browser_hello(NAME), 256);
        expect_name(&hello::read(&bytes));
        bencher.bench(|| hello::read(black_box(&bytes)));
    }

    /// The first half of the browser hello: the router reads again after each read until the hello is whole.
    #[divan::bench]
    fn browser_incomplete(bencher: Bencher<'_, '_>) {
        let bytes = records(&browser_hello(NAME), 1 << 14);
        let half = &bytes[..bytes.len() / 2];
        assert_eq!(hello::read(half), hello::Hello::Incomplete);
        bencher.bench(|| hello::read(black_box(half)));
    }
}

/// A new connection's whole decision: read the hello, then look its name up in a table of [`ROWS`] names.
#[divan::bench]
fn connection_decision(bencher: Bencher<'_, '_>) {
    let table = Table::from_snapshot(snapshot()).expect("a valid snapshot");
    let bytes = records(&browser_hello(name_of(1242).as_bytes()), 1 << 14);
    let client = std::net::Ipv4Addr::new(198, 51, 100, 20).into();
    bencher.bench(|| match hello::read(black_box(&bytes)) {
        Hello::Name(name) => matches!(
            table.decide(&name, Freshness::Fresh, client),
            krishiv_router::table::Decision::Connect(_)
        ),
        _ => false,
    });
}

/// The table from a snapshot of [`ROWS`] names as the stream and the snapshot file carry it (JSON).
#[divan::bench(sample_count = 20)]
fn table_from_snapshot_json(bencher: Bencher<'_, '_>) {
    let text = serde_json::to_vec(&snapshot()).expect("serializable");
    bencher.bench(|| {
        let snapshot: Snapshot = serde_json::from_slice(black_box(&text)).expect("a snapshot");
        Table::from_snapshot(snapshot).expect("a valid snapshot")
    });
}
