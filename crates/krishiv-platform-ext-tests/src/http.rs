// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A plain-HTTP/1.1 transport for the MinIO tests: one connection a request (`connection: close`), the answer read
//! to the end, a chunked body decoded. `https` is refused: the tests talk to a loopback MinIO. [`put_to`] sends a
//! part to its pre-signed URL, [`get_from`] reads an object from its own.

use std::fmt::Write as _;
use std::io;

use krishiv_platform_ext::storage::sigv4::HttpRequest;
use krishiv_platform_ext::storage::{HttpResponse, S3Transport};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Sends each request on a new TCP connection.
#[derive(Debug, Clone, Copy, Default)]
pub struct TcpTransport;

impl S3Transport for TcpTransport {
    async fn send(&self, request: HttpRequest) -> io::Result<HttpResponse> {
        if request.scheme != "http" {
            return Err(io::Error::other(
                "the test transport speaks plain http only",
            ));
        }
        let mut stream = TcpStream::connect(&request.host).await?;
        stream.write_all(&head(&request)).await?;
        stream.write_all(&request.body).await?;
        let Some(max) = request.max_response_body else {
            let mut raw = Vec::new();
            stream.read_to_end(&mut raw).await?;
            return parse(&raw);
        };
        // Read until the end, stopping as soon as the decoded body passes `max`: chunk framing never counts.
        let mut raw = Vec::new();
        let mut buf = vec![0; 16 * 1024];
        let over = || io::Error::from(io::ErrorKind::FileTooLarge);
        let mut count = BodyCount::default();
        loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if count.update(&raw)? > max {
                return Err(over());
            }
        }
        let response = parse(&raw)?;
        if u64::try_from(response.body.len()).is_ok_and(|n| n > max) {
            return Err(over());
        }
        Ok(response)
    }
}

/// The request line and headers, with `host`, `content-length` and `connection: close` added when missing.
fn head(request: &HttpRequest) -> Vec<u8> {
    let query = request.encoded_query();
    let mut target = request.encoded_path();
    if !query.is_empty() {
        target.push('?');
        target.push_str(&query);
    }
    let mut out = format!("{} {target} HTTP/1.1\r\n", request.method.as_str());
    if request.header("host").is_none() {
        let _ = write!(out, "host: {}\r\n", request.host);
    }
    for (name, value) in &request.headers {
        let _ = write!(out, "{name}: {value}\r\n");
    }
    let _ = write!(out, "content-length: {}\r\n", request.body.len());
    out.push_str("connection: close\r\n\r\n");
    out.into_bytes()
}

/// The most bytes of headers, of one chunk-size line or of the trailers after the last chunk.
const LINE_ROOM: usize = 64 * 1024;

/// The body bytes a partly read answer has decoded so far, a cut-off chunk counted by the part that is there,
/// kept between reads of one growing answer. Framing is bounded apart from the body: headers and trailers by
/// [`LINE_ROOM`], each size line too, and every chunk before the last carries at least one byte, so an endless
/// answer always passes the body limit. The headers' end and every whole chunk are parsed once, so each read
/// parses only what is new.
#[derive(Default)]
struct BodyCount {
    /// Where the headers were looked for up to, while their end is not found.
    scanned: usize,
    /// Where the body starts and whether it is chunked, once the headers' end is found.
    body: Option<(usize, bool)>,
    /// Where the next chunk's size line starts, and the bytes of the whole chunks before it.
    next: usize,
    whole: u64,
}

impl BodyCount {
    /// The decoded body bytes of `raw`, the answer so far; `raw` only grows between calls.
    fn update(&mut self, raw: &[u8]) -> io::Result<u64> {
        let (start, chunked) = match self.body {
            Some(found) => found,
            None => {
                let from = self.scanned.saturating_sub(3);
                let Some(at) = raw[from..].windows(4).position(|w| w == b"\r\n\r\n") else {
                    self.scanned = raw.len();
                    return if raw.len() > LINE_ROOM {
                        Err(bad("the headers are too long"))
                    } else {
                        Ok(0)
                    };
                };
                let split = from + at;
                let head = String::from_utf8_lossy(&raw[..split]).to_ascii_lowercase();
                let chunked = head
                    .split("\r\n")
                    .filter_map(|line| line.split_once(':'))
                    .any(|(k, v)| k.trim() == "transfer-encoding" && v.trim() == "chunked");
                self.body = Some((split + 4, chunked));
                self.next = split + 4;
                (split + 4, chunked)
            }
        };
        if !chunked {
            return Ok(u64::try_from(raw.len() - start).unwrap_or(u64::MAX));
        }
        loop {
            let body = &raw[self.next..];
            let Some(eol) = body.windows(2).position(|w| w == b"\r\n") else {
                return if body.len() > LINE_ROOM {
                    Err(bad("a chunk size line is too long"))
                } else {
                    Ok(self.whole)
                };
            };
            if eol > LINE_ROOM {
                return Err(bad("a chunk size line is too long"));
            }
            let line =
                std::str::from_utf8(&body[..eol]).map_err(|_| bad("a chunk size is not text"))?;
            let size_hex = line.split(';').next().unwrap_or_default().trim();
            let size =
                u64::from_str_radix(size_hex, 16).map_err(|_| bad("a chunk size is not hex"))?;
            let rest = &body[eol + 2..];
            if size == 0 {
                return if rest.len() > LINE_ROOM {
                    Err(bad("the trailers are too long"))
                } else {
                    Ok(self.whole)
                };
            }
            let here = usize::try_from(size).map_or(rest.len(), |s| s.min(rest.len()));
            let decoded = self
                .whole
                .saturating_add(u64::try_from(here).unwrap_or(u64::MAX));
            if u64::try_from(rest.len()).is_ok_and(|n| n < size.saturating_add(2)) {
                // A cut-off chunk: counted, not kept, so the next read parses it again from its size line.
                return Ok(decoded);
            }
            self.whole = decoded;
            self.next += eol + 2 + here + 2;
        }
    }
}

fn bad(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}

/// An answer read to the end of the connection.
fn parse(raw: &[u8]) -> io::Result<HttpResponse> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| bad("no end of the headers"))?;
    let head = std::str::from_utf8(&raw[..split]).map_err(|_| bad("headers not UTF-8"))?;
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| bad("no status line"))?;
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_owned()))
        .collect();
    let mut body = raw[split + 4..].to_vec();
    let chunked = headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.eq_ignore_ascii_case("chunked"));
    if chunked {
        body = dechunk(&body)?;
    }
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

fn dechunk(mut raw: &[u8]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = raw
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| bad("a chunk has no size line"))?;
        let line = std::str::from_utf8(&raw[..eol]).map_err(|_| bad("a chunk size is not text"))?;
        let size_hex = line.split(';').next().unwrap_or_default().trim();
        let size =
            usize::from_str_radix(size_hex, 16).map_err(|_| bad("a chunk size is not hex"))?;
        if size == 0 {
            return Ok(out);
        }
        let start = eol + 2;
        let data = raw
            .get(start..start + size)
            .ok_or_else(|| bad("a chunk is cut short"))?;
        out.extend_from_slice(data);
        raw = raw.get(start + size + 2..).unwrap_or_default();
    }
}

/// Sends `body` to a part's pre-signed URL as a browser or the CLI would; the answer's status and `ETag`. The
/// `content-length` sent is the body's own, as a client's HTTP stack sets it: the URL's signed one is not copied,
/// so a body of another size fails the signature.
///
/// # Errors
/// When the URL is not plain `http` or the request cannot be sent.
pub async fn put_to(
    url: &krishiv_platform_ext::storage::PartUrl,
    body: &[u8],
) -> Result<(u16, Option<String>), crate::Error> {
    let rest = url.url.strip_prefix("http://").ok_or("not an http URL")?;
    let (host, target) = rest.split_at(rest.find('/').ok_or("no path")?);
    let mut head = format!(
        "PUT {target} HTTP/1.1\r\nhost: {host}\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (k, v) in url
        .headers
        .iter()
        .filter(|(k, _)| !k.eq_ignore_ascii_case("content-length"))
    {
        write!(head, "{k}: {v}\r\n")?;
    }
    head.push_str("connection: close\r\n\r\n");
    let mut stream = TcpStream::connect(host).await?;
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(body).await?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await?;
    let answer = String::from_utf8_lossy(&answer);
    let status = answer.split(' ').nth(1).unwrap_or_default().parse()?;
    let etag = answer
        .split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("etag"))
        .map(|(_, v)| v.trim().to_owned());
    Ok((status, etag))
}

/// `GET`s a pre-signed read URL as a browser does, with no header of its own.
///
/// # Errors
/// When the URL is not plain `http`, the request cannot be sent, or the answer is not HTTP.
pub async fn get_from(url: &str) -> Result<HttpResponse, crate::Error> {
    let rest = url.strip_prefix("http://").ok_or("not an http URL")?;
    let (host, target) = rest.split_at(rest.find('/').ok_or("no path")?);
    let head = format!("GET {target} HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n");
    let mut stream = TcpStream::connect(host).await?;
    stream.write_all(head.as_bytes()).await?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    Ok(parse(&raw)?)
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::unwrap_used,
        reason = "a test fixture that does not parse fails the test at once"
    )]

    use krishiv_platform_ext::storage::S3Transport;
    use krishiv_platform_ext::storage::sigv4::{HttpRequest, Method};

    use std::io;

    use super::{BodyCount, TcpTransport, head, parse};

    /// A fresh [`BodyCount`] over one answer.
    fn decoded_so_far(raw: &[u8]) -> io::Result<u64> {
        BodyCount::default().update(raw)
    }

    #[test]
    fn the_head_carries_the_encoded_target_and_length() {
        let mut request = HttpRequest::new(Method::Put, "http", "127.0.0.1:9", "/b/a b");
        request.query.push(("x".to_owned(), "1 2".to_owned()));
        request.body = b"abc".to_vec();
        let text = String::from_utf8(head(&request)).unwrap();
        assert!(text.starts_with("PUT /b/a%20b?x=1%202 HTTP/1.1\r\nhost: 127.0.0.1:9\r\n"));
        assert!(text.ends_with("content-length: 3\r\nconnection: close\r\n\r\n"));
    }

    #[test]
    fn answers_parse_plain_and_chunked() {
        let plain = parse(b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\n\r\nno").unwrap();
        assert_eq!((plain.status, plain.body.as_slice()), (404, &b"no"[..]));
        assert_eq!(
            plain.headers[0],
            ("content-length".to_owned(), "2".to_owned())
        );
        let chunked = parse(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x=y\r\nde\r\n0\r\n\r\n",
        )
        .unwrap();
        assert_eq!(chunked.body, b"abcde");
        for broken in [
            &b"HTTP/1.1 200 OK"[..],
            b"\xff\r\n\r\n",
            b"garbage\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nab",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3",
        ] {
            assert!(parse(broken).is_err());
        }
    }

    #[tokio::test]
    async fn https_is_refused() {
        let request = HttpRequest::new(Method::Get, "https", "127.0.0.1:9", "/");
        assert!(TcpTransport.send(request).await.is_err());
    }

    /// The answer's body is cut off past the request's limit, by its length and by a body without an end.
    #[tokio::test]
    async fn a_body_past_the_limit_is_too_large() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (body, limit, fits) in [(8, 8, true), (9, 8, false), (4 << 20, 8, false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                assert!(n > 0);
                sock.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.unwrap();
                // The reader may be gone before the end.
                let _ = sock.write_all(&vec![b'x'; body]).await;
            });
            let mut request = HttpRequest::new(Method::Get, "http", &addr.to_string(), "/x");
            request.max_response_body = Some(limit);
            let got = TcpTransport.send(request).await;
            server.await.unwrap();
            match got {
                Ok(answer) => assert!(fits && answer.body.len() == body),
                Err(e) => assert!(!fits && e.kind() == std::io::ErrorKind::FileTooLarge, "{e}"),
            }
        }
    }

    /// One-byte chunks: the framing is five times the body, which still fits its limit; chunks past it do not.
    #[tokio::test]
    async fn chunk_framing_does_not_count_against_the_limit() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for (chunks, limit, fits) in [(40_000_usize, 65_536, true), (70_000, 65_536, false)] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server = tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0; 4096];
                assert!(sock.read(&mut buf).await.unwrap() > 0);
                let mut answer = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
                for _ in 0..chunks {
                    answer.extend_from_slice(b"1\r\nx\r\n");
                }
                answer.extend_from_slice(b"0\r\n\r\n");
                // The reader may be gone before the end.
                let _ = sock.write_all(&answer).await;
            });
            let mut request = HttpRequest::new(Method::Get, "http", &addr.to_string(), "/x");
            request.max_response_body = Some(limit);
            let got = TcpTransport.send(request).await;
            server.await.unwrap();
            match got {
                Ok(answer) => assert!(fits && answer.body.len() == chunks),
                Err(e) => assert!(!fits && e.kind() == std::io::ErrorKind::FileTooLarge, "{e}"),
            }
        }
    }

    /// Framing without a body is refused as bad data, not read without end.
    #[test]
    fn endless_framing_is_bad_data() {
        let long_head = [b"HTTP/1.1 200 OK\r\nx: ".as_slice(), &vec![b'a'; 70_000]].concat();
        let long_line = [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;".as_slice(),
            &vec![b'a'; 70_000],
        ]
        .concat();
        let long_trailers = [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n".as_slice(),
            &vec![b'a'; 70_000],
        ]
        .concat();
        let found_line = [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n1;".as_slice(),
            &vec![b'a'; 70_000],
            b"\r\n",
        ]
        .concat();
        for raw in [long_head, long_line, long_trailers, found_line] {
            let e = decoded_so_far(&raw).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
        }
        let partial = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nab";
        assert_eq!(decoded_so_far(partial).unwrap(), 2);
        assert_eq!(decoded_so_far(b"HTTP/1.1 200 OK\r\n").unwrap(), 0);
        assert!(
            decoded_so_far(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n").is_err()
        );
    }

    #[test]
    fn the_kept_count_matches_a_count_from_the_start_at_every_length() {
        let answers: [&[u8]; 2] = [
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n3;x=1\r\nabc\r\n2\r\nde\r\n1\r\nf\r\n0\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd",
        ];
        for answer in answers {
            let mut kept = BodyCount::default();
            for end in 0..=answer.len() {
                let part = &answer[..end];
                assert_eq!(
                    kept.update(part).unwrap(),
                    decoded_so_far(part).unwrap(),
                    "{end}"
                );
            }
        }
        // Read in two halves, a size line split between them.
        let mut kept = BodyCount::default();
        let answer = answers[0];
        let cut = answer.windows(3).position(|w| w == b"de\r").unwrap() - 2;
        assert_eq!(kept.update(&answer[..cut]).unwrap(), 3);
        assert_eq!(kept.update(answer).unwrap(), 6);
    }

    #[tokio::test]
    async fn a_round_trip_on_a_local_listener() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        let request = HttpRequest::new(Method::Get, "http", &addr.to_string(), "/x");
        let answer = TcpTransport.send(request).await.unwrap();
        assert_eq!((answer.status, answer.body.as_slice()), (200, &b"ok"[..]));
        assert!(server.await.unwrap().starts_with("GET /x HTTP/1.1\r\n"));
    }
}
