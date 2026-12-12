// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! The ClientHello reader (router.md section 2, step 2; section 8): the bytes a client sent first, as TLS
//! records, in; the server name of its `server_name` extension out. Nothing else is decided from the hello (no
//! ALPN, no other extension), and the bytes are never logged, only the parsed name.
//!
//! The hello may be spread over several handshake records; the reader joins their fragments. An ECH hello is
//! read by its outer name (we publish no ECH configuration, so the outer name is the real one). The reader sees
//! untrusted bytes before anything else does: every length is checked against what is there, and it never
//! panics (fuzzed by `fuzz_hello` in the tests).

/// The most bytes read for one hello (16 KiB): a hello not complete by then is refused. The bound is on bytes
/// read, record headers included, so a legal hello whose body is close to 16 KiB is refused too; browsers' and
/// drivers' hellos are a few hundred bytes to about 2 KiB (post-quantum key shares included).
pub const MAX_HELLO_BYTES: usize = 16 * 1024;

/// What the bytes read so far say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Hello {
    /// The hello is not complete yet: read more (up to [`MAX_HELLO_BYTES`] in all).
    Incomplete,
    /// A complete hello naming this host, lower case.
    Name(String),
    /// Not a hello the router serves: close the connection (the counter takes the reason).
    Refused(Refusal),
}

/// Why a hello is refused (router.md section 2, step 2: "no SNI, not ours, malformed, too slow"). The router
/// adds `TooSlow` for the 5 s read bound, which this reader does not see.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Refusal {
    /// The first record is not a TLS handshake record, or the handshake is not a ClientHello.
    NotTls,
    /// A length or a field does not fit the TLS 1.2/1.3 ClientHello grammar.
    Malformed,
    /// No `server_name` extension, or one with no host name.
    NoName,
    /// The host name is not a DNS name (RFC 6066 section 3: ASCII, no trailing dot).
    BadName,
    /// More than [`MAX_HELLO_BYTES`] without a complete hello.
    TooLarge,
}

impl Refusal {
    /// The counter's label for this reason.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotTls => "not_tls",
            Self::Malformed => "malformed",
            Self::NoName => "no_name",
            Self::BadName => "bad_name",
            Self::TooLarge => "too_large",
        }
    }
}

const RECORD_HANDSHAKE: u8 = 22;
const HANDSHAKE_CLIENT_HELLO: u8 = 1;
const EXT_SERVER_NAME: u16 = 0;
const NAME_TYPE_HOST: u8 = 0;
/// RFC 8446 section 5.1: a record's fragment is at most 2^14 bytes.
const MAX_FRAGMENT: usize = 1 << 14;
const RECORD_HEADER: usize = 5;
const HANDSHAKE_HEADER: usize = 4;

/// Reads the server name from the bytes received so far.
#[must_use]
pub fn read(buf: &[u8]) -> Hello {
    match join_handshake(buf) {
        Ok(Some(body)) => parse_client_hello(&body),
        Ok(None) => incomplete(buf.len()),
        Err(refusal) => Hello::Refused(refusal),
    }
}

fn incomplete(read: usize) -> Hello {
    if read >= MAX_HELLO_BYTES {
        Hello::Refused(Refusal::TooLarge)
    } else {
        Hello::Incomplete
    }
}

/// Joins the handshake records' fragments until the first handshake message is complete; returns its body
/// (after the 4-byte handshake header), `None` while more bytes are needed.
fn join_handshake(buf: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
    let mut joined = Vec::new();
    let mut at = 0;
    loop {
        let Some(header) = buf.get(at..at + RECORD_HEADER) else {
            if at == 0 && buf.first().is_some_and(|b| *b != RECORD_HANDSHAKE) {
                return Err(Refusal::NotTls);
            }
            return Ok(None);
        };
        if header[0] != RECORD_HANDSHAKE {
            return Err(if at == 0 {
                Refusal::NotTls
            } else {
                Refusal::Malformed
            });
        }
        // Any 3.x record version: a hello's record says 3.1 (RFC 8446 section 5.1), some clients 3.0 or 3.3.
        if header[1] != 3 {
            return Err(Refusal::NotTls);
        }
        let len = usize::from(u16::from_be_bytes([header[3], header[4]]));
        if len == 0 || len > MAX_FRAGMENT {
            return Err(Refusal::Malformed);
        }
        let start = at + RECORD_HEADER;
        let Some(fragment) = buf.get(start..start + len) else {
            return Ok(None);
        };
        joined.extend_from_slice(fragment);
        at = start + len;
        if let Some(head) = joined.get(..HANDSHAKE_HEADER) {
            if head[0] != HANDSHAKE_CLIENT_HELLO {
                return Err(Refusal::NotTls);
            }
            let body_len =
                usize::from(head[1]) << 16 | usize::from(head[2]) << 8 | usize::from(head[3]);
            if body_len + HANDSHAKE_HEADER > MAX_HELLO_BYTES {
                return Err(Refusal::TooLarge);
            }
            if joined.len() >= HANDSHAKE_HEADER + body_len {
                // The bound is on bytes received: the records that carried the hello, headers included. Bytes
                // after the record that completes it are not counted.
                if at > MAX_HELLO_BYTES {
                    return Err(Refusal::TooLarge);
                }
                joined.truncate(HANDSHAKE_HEADER + body_len);
                joined.drain(..HANDSHAKE_HEADER);
                return Ok(Some(joined));
            }
        }
    }
}

/// A reader over one slice that refuses any read past its end.
struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Refusal> {
        if n > self.rest.len() {
            return Err(Refusal::Malformed);
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn u8(&mut self) -> Result<u8, Refusal> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16, Refusal> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    /// A vector with a one-byte length.
    fn vec8(&mut self) -> Result<&'a [u8], Refusal> {
        let n = usize::from(self.u8()?);
        self.take(n)
    }

    /// A vector with a two-byte length.
    fn vec16(&mut self) -> Result<&'a [u8], Refusal> {
        let n = usize::from(self.u16()?);
        self.take(n)
    }
}

/// RFC 8446 section 4.1.2 (and RFC 5246 section 7.4.1.2, the same layout): the ClientHello body.
fn parse_client_hello(body: &[u8]) -> Hello {
    match client_hello_name(body) {
        Ok(name) => Hello::Name(name),
        Err(refusal) => Hello::Refused(refusal),
    }
}

fn client_hello_name(body: &[u8]) -> Result<String, Refusal> {
    let mut c = Cursor { rest: body };
    let version = c.u16()?;
    if version >> 8 != 3 {
        return Err(Refusal::NotTls);
    }
    c.take(32)?; // random
    if c.vec8()?.len() > 32 {
        return Err(Refusal::Malformed); // legacy_session_id <0..32>
    }
    let suites = c.vec16()?;
    if suites.len() < 2 || suites.len() % 2 != 0 {
        return Err(Refusal::Malformed);
    }
    if c.vec8()?.is_empty() {
        return Err(Refusal::Malformed); // compression methods <1..2^8-1>
    }
    if c.rest.is_empty() {
        return Err(Refusal::NoName); // a hello with no extensions at all
    }
    let mut exts = Cursor { rest: c.vec16()? };
    if !c.rest.is_empty() {
        return Err(Refusal::Malformed);
    }
    // One bit per extension type: no type twice, in constant time per extension.
    let mut seen = [0u64; 1024];
    let mut name = None;
    while !exts.rest.is_empty() {
        let kind = exts.u16()?;
        let data = exts.vec16()?;
        // RFC 8446 section 4.2: no extension type twice.
        let (word, bit) = (usize::from(kind >> 6), 1u64 << (kind & 63));
        if seen[word] & bit != 0 {
            return Err(Refusal::Malformed);
        }
        seen[word] |= bit;
        if kind == EXT_SERVER_NAME {
            name = Some(server_name(data)?);
        }
    }
    name.ok_or(Refusal::NoName)
}

/// RFC 6066 section 3: `ServerNameList`; the one `host_name` entry.
fn server_name(data: &[u8]) -> Result<String, Refusal> {
    let mut c = Cursor { rest: data };
    let mut list = Cursor { rest: c.vec16()? };
    if !c.rest.is_empty() {
        return Err(Refusal::Malformed);
    }
    let mut host = None;
    let mut seen = [false; 256];
    while !list.rest.is_empty() {
        let kind = list.u8()?;
        let value = list.vec16()?;
        // "The ServerNameList MUST NOT contain more than one name of the same name_type": any type, known or not.
        if std::mem::replace(&mut seen[usize::from(kind)], true) {
            return Err(Refusal::Malformed);
        }
        if kind == NAME_TYPE_HOST {
            host = Some(value);
        }
    }
    let host = host.ok_or(Refusal::NoName)?;
    host_name(host)
}

/// A DNS host name: 1 to 253 bytes of letters, digits, `-` and `.`, labels of 1 to 63 bytes that start and end
/// with a letter or digit, no trailing dot, and not an IPv4 literal (RFC 6066 section 3: "Literal IPv4 and IPv6
/// addresses are not permitted"). Returned in lower case, the form of the table's names.
fn host_name(raw: &[u8]) -> Result<String, Refusal> {
    if raw.is_empty() {
        return Err(Refusal::NoName);
    }
    if raw.len() > 253 {
        return Err(Refusal::BadName);
    }
    for label in raw.split(|b| *b == b'.') {
        if label.is_empty() || label.len() > 63 {
            return Err(Refusal::BadName);
        }
        if !label
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
            || label.first() == Some(&b'-')
            || label.last() == Some(&b'-')
        {
            return Err(Refusal::BadName);
        }
    }
    // Every byte is ASCII by now.
    if std::str::from_utf8(raw).is_ok_and(|s| s.parse::<std::net::Ipv4Addr>().is_ok()) {
        return Err(Refusal::BadName);
    }
    Ok(raw
        .iter()
        .map(|b| char::from(b.to_ascii_lowercase()))
        .collect())
}

#[cfg(test)]
mod tests {
    //! Tests of the ClientHello reader: built hellos, split records, every refusal, and a seeded fuzz loop.

    use super::{Hello, MAX_HELLO_BYTES, Refusal, read};
    use crate::tests::{body, ext, handshake, hello_for, records, sni_ext};

    #[test]
    fn a_hello_gives_its_name_in_lower_case() {
        assert_eq!(
            read(&hello_for(b"Spark.AbC.local.example.com")),
            Hello::Name("spark.abc.local.example.com".into())
        );
    }

    #[test]
    fn every_prefix_of_a_hello_is_incomplete() {
        let bytes = hello_for(b"a.example.com");
        for n in 0..bytes.len() {
            assert_eq!(read(&bytes[..n]), Hello::Incomplete, "prefix of {n} bytes");
        }
    }

    #[test]
    fn a_hello_spread_over_small_records_is_joined() {
        let mut exts = sni_ext(&[(0, b"x.example.com")]);
        exts.extend(ext(21, &[0; 300])); // padding
        let msg = handshake(&body(Some(&exts)));
        for chunk in [1, 7, 64, 500] {
            assert_eq!(
                read(&records(&msg, chunk)),
                Hello::Name("x.example.com".into()),
                "chunk {chunk}"
            );
        }
    }

    #[test]
    fn bytes_after_the_hello_are_left_alone() {
        let mut bytes = hello_for(b"a.example.com");
        bytes.extend_from_slice(&[20, 3, 3, 0, 1, 1, 0xff, 0xff]);
        assert_eq!(read(&bytes), Hello::Name("a.example.com".into()));
    }

    #[test]
    fn what_is_not_tls_is_refused_from_the_first_byte() {
        assert_eq!(read(b"G"), Hello::Refused(Refusal::NotTls));
        assert_eq!(read(b"GET / HTTP/1.1\r\n"), Hello::Refused(Refusal::NotTls));
        assert_eq!(read(&[22, 2, 0, 0, 5]), Hello::Refused(Refusal::NotTls));
        // A handshake that is not a ClientHello (a ServerHello).
        let mut msg = handshake(&body(None));
        msg[0] = 2;
        assert_eq!(
            read(&records(&msg, 1 << 14)),
            Hello::Refused(Refusal::NotTls)
        );
        // A hello whose own version is not 3.x.
        let mut b = body(Some(&sni_ext(&[(0, b"a.b")])));
        b[0] = 4;
        assert_eq!(
            read(&records(&handshake(&b), 1 << 14)),
            Hello::Refused(Refusal::NotTls)
        );
    }

    #[test]
    fn a_hello_without_a_name_is_refused() {
        let none = records(&handshake(&body(None)), 1 << 14);
        assert_eq!(read(&none), Hello::Refused(Refusal::NoName));
        let other = records(&handshake(&body(Some(&ext(10, &[0, 2, 0, 29])))), 1 << 14);
        assert_eq!(read(&other), Hello::Refused(Refusal::NoName));
        let not_host = records(&handshake(&body(Some(&sni_ext(&[(1, b"a.b")])))), 1 << 14);
        assert_eq!(read(&not_host), Hello::Refused(Refusal::NoName));
        assert_eq!(read(&hello_for(b"")), Hello::Refused(Refusal::NoName));
    }

    #[test]
    fn a_name_that_is_not_a_dns_name_is_refused() {
        let long_label = [b'a'; 64];
        let long_name = [b"a.".as_slice(); 127].concat();
        for bad in [
            b"a.example.com.".as_slice(),
            b".a.example.com",
            b"a..b",
            b"a_b.example.com",
            b"a b",
            b"d\xc3\xa9j\xc3\xa0.example.com",
            &long_label,
            &long_name[..253 + 1],
        ] {
            assert_eq!(
                read(&hello_for(bad)),
                Hello::Refused(Refusal::BadName),
                "{bad:?}"
            );
        }
        let ok_label = [b'a'; 63];
        assert!(matches!(read(&hello_for(&ok_label)), Hello::Name(_)));
    }

    #[test]
    fn malformed_hellos_are_refused() {
        let name = sni_ext(&[(0, b"a.b")]);
        // Two host names, an extension twice, a list with trailing bytes.
        let two = records(
            &handshake(&body(Some(&sni_ext(&[(0, b"a.b"), (0, b"c.d")])))),
            1 << 14,
        );
        assert_eq!(read(&two), Hello::Refused(Refusal::Malformed));
        let twice = records(
            &handshake(&body(Some(&[name.clone(), name.clone()].concat()))),
            1 << 14,
        );
        assert_eq!(read(&twice), Hello::Refused(Refusal::Malformed));
        let mut trailing = body(Some(&name));
        trailing.push(0);
        assert_eq!(
            read(&records(&handshake(&trailing), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        let inner = ext(0, &[0, 6, 0, 0, 3, b'a', b'.', b'b', 0]);
        assert_eq!(
            read(&records(&handshake(&body(Some(&inner))), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        // A session id over 32 bytes, an odd or empty cipher list, no compression method.
        let mut b = body(Some(&name));
        b[34] = 33;
        assert_eq!(
            read(&records(&handshake(&b), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        let mut b = body(Some(&name));
        b[67..69].copy_from_slice(&[0, 3]);
        assert_eq!(
            read(&records(&handshake(&b), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        let mut b = body(Some(&name));
        b[67..69].copy_from_slice(&[0, 0]);
        assert_eq!(
            read(&records(&handshake(&b), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        let mut b = body(Some(&name));
        b[73] = 0;
        assert_eq!(
            read(&records(&handshake(&b), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
        // An empty record, a record over 2^14, a non-handshake record between the hello's records.
        assert_eq!(read(&[22, 3, 1, 0, 0]), Hello::Refused(Refusal::Malformed));
        assert_eq!(
            read(&[22, 3, 1, 0x40, 0x01]),
            Hello::Refused(Refusal::Malformed)
        );
        let mut split = records(&handshake(&body(Some(&name))), 10);
        split[15] = 23;
        assert_eq!(read(&split), Hello::Refused(Refusal::Malformed));
        // A ClientHello that ends inside its fields.
        assert_eq!(
            read(&records(&handshake(&[3, 3, 0]), 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
    }

    #[test]
    fn a_hello_that_does_not_fit_16_kib_is_refused() {
        let big = handshake(&body(Some(&ext(21, &[0; MAX_HELLO_BYTES]))));
        assert_eq!(
            read(&records(&big, 1 << 14)),
            Hello::Refused(Refusal::TooLarge)
        );
        // A hello that says 16 KiB minus a little but never ends: refused once 16 KiB has been read.
        let mut msg = handshake(&body(Some(&ext(21, &[0; MAX_HELLO_BYTES - 200]))));
        msg.truncate(MAX_HELLO_BYTES - 300);
        let bytes = records(&msg, 100);
        assert!(bytes.len() >= MAX_HELLO_BYTES);
        assert_eq!(read(&bytes), Hello::Refused(Refusal::TooLarge));
        assert_eq!(read(&bytes[..MAX_HELLO_BYTES - 1]), Hello::Incomplete);
    }

    #[test]
    fn the_16_kib_bound_counts_record_headers_and_not_what_follows() {
        let exts = [
            sni_ext(&[(0, b"a.k")]),
            ext(21, &[0; MAX_HELLO_BYTES - 400]),
        ]
        .concat();
        let msg = handshake(&body(Some(&exts)));
        // In one record the hello fits; more bytes after it do not count.
        let mut one = records(&msg, 1 << 14);
        assert!(one.len() <= MAX_HELLO_BYTES);
        one.extend_from_slice(&[0; 1000]);
        assert_eq!(read(&one), Hello::Name("a.k".into()));
        // In records of 100 bytes the same hello takes more than 16 KiB on the wire.
        let small = records(&msg, 100);
        assert!(small.len() > MAX_HELLO_BYTES);
        assert_eq!(read(&small), Hello::Refused(Refusal::TooLarge));
    }

    #[test]
    fn a_name_type_twice_is_malformed_whatever_the_type() {
        let twice = handshake(&body(Some(&sni_ext(&[(0, b"a.k"), (7, b"x"), (7, b"y")]))));
        assert_eq!(
            read(&records(&twice, 1 << 14)),
            Hello::Refused(Refusal::Malformed)
        );
    }

    #[test]
    fn ipv4_literals_and_edge_hyphens_are_bad_names() {
        for bad in [&b"10.0.0.1"[..], b"-a.k", b"a-.k", b"a.-k", b"a.k-"] {
            assert_eq!(
                read(&hello_for(bad)),
                Hello::Refused(Refusal::BadName),
                "{bad:?}"
            );
        }
        for good in [&b"a-b.k"[..], b"1a.k", b"10.0.0.1.k", b"0.k"] {
            assert!(matches!(read(&hello_for(good)), Hello::Name(_)), "{good:?}");
        }
    }

    #[test]
    fn every_refusal_has_its_label() {
        let labels: Vec<_> = [
            Refusal::NotTls,
            Refusal::Malformed,
            Refusal::NoName,
            Refusal::BadName,
            Refusal::TooLarge,
        ]
        .iter()
        .map(|r| r.label())
        .collect();
        assert_eq!(
            labels,
            ["not_tls", "malformed", "no_name", "bad_name", "too_large"]
        );
    }

    /// A seeded fuzz loop (xorshift): random bytes and single-byte mutations, truncations and splices of a real
    /// hello never panic, and a mutated hello either names a DNS name or is refused or incomplete.
    #[test]
    fn fuzz_hello() {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let seed = hello_for(b"seed.example.com");
        for round in 0..20_000 {
            let mut bytes = if round % 4 == 0 {
                let n = (next() % 600) as usize;
                let mut v: Vec<u8> = (0..n).map(|_| next() as u8).collect();
                if let Some(first) = v.first_mut() {
                    *first = 22;
                }
                v
            } else {
                seed.clone()
            };
            for _ in 0..(next() % 4) {
                if bytes.is_empty() {
                    break;
                }
                let at = (next() as usize) % bytes.len();
                match next() % 3 {
                    0 => bytes[at] = next() as u8,
                    1 => bytes.truncate(at),
                    _ => bytes.insert(at, next() as u8),
                }
            }
            if let Hello::Name(name) = read(&bytes) {
                assert!(name.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'-'
                    || b == b'.'));
            }
        }
    }
}
