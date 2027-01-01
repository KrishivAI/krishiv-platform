// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The Krishiv router: it reads the server name of a TLS ClientHello without ending TLS, looks the name up in
//! the address table that `platformd` streams to it, and copies the connection's bytes to the compute member
//! that serves the name, unless the workspace's network allowlist refuses the client's address ([`table`]). It ends no client TLS and reads no token; its one key is the program leaf it presents to
//! `platformd`, held in memory only ([`tls`]).

pub mod config;
pub mod conn;
pub mod follow;
pub mod hello;
pub mod hold;
pub mod network;
pub mod proxy;
pub mod refusals;
pub mod server;
pub mod snapfile;
pub mod source;
pub mod stream;
pub mod table;
pub mod tls;
pub mod wake;
pub mod wake_call;

#[cfg(test)]
mod tests {
    //! What the modules' tests share: ClientHello builders, and directories that are private to this user.

    #![expect(
        clippy::unwrap_used,
        reason = "tests: a failed unwrap is the test failing"
    )]
    use std::fs::DirBuilder;
    use std::os::unix::fs::DirBuilderExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::time::SystemTime;

    /// A new directory of mode 0700 (short enough for a Unix socket's path). `mkdir` refuses a path that exists,
    /// so another user's directory or link is never used.
    pub(crate) fn test_dir(tag: &str) -> PathBuf {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let t = SystemTime::UNIX_EPOCH.elapsed().unwrap().subsec_nanos();
        // Test only, and the mkdir below is exclusive and mode 0700, so no one else can have made this directory.
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let base = std::env::temp_dir();
        let path = base.join(format!("kr-{tag}-{}-{n}-{t}", std::process::id()));
        DirBuilder::new().mode(0o700).create(&path).unwrap();
        path
    }

    pub(crate) fn u16be(n: usize) -> [u8; 2] {
        u16::try_from(n).map_or([0xff, 0xff], u16::to_be_bytes)
    }

    pub(crate) fn ext(kind: u16, data: &[u8]) -> Vec<u8> {
        let mut v = kind.to_be_bytes().to_vec();
        v.extend_from_slice(&u16be(data.len()));
        v.extend_from_slice(data);
        v
    }

    pub(crate) fn sni_ext(names: &[(u8, &[u8])]) -> Vec<u8> {
        let mut list = Vec::new();
        for (kind, name) in names {
            list.push(*kind);
            list.extend_from_slice(&u16be(name.len()));
            list.extend_from_slice(name);
        }
        let mut data = u16be(list.len()).to_vec();
        data.extend_from_slice(&list);
        ext(0, &data)
    }

    /// A ClientHello body with these extensions (already encoded, joined).
    pub(crate) fn body(exts: Option<&[u8]>) -> Vec<u8> {
        let mut b = vec![3, 3];
        b.extend_from_slice(&[7; 32]);
        b.push(32);
        b.extend_from_slice(&[9; 32]);
        b.extend_from_slice(&[0, 4, 0x13, 0x01, 0x13, 0x02]);
        b.extend_from_slice(&[1, 0]);
        if let Some(exts) = exts {
            b.extend_from_slice(&u16be(exts.len()));
            b.extend_from_slice(exts);
        }
        b
    }

    pub(crate) fn handshake(body: &[u8]) -> Vec<u8> {
        let n = body.len();
        let mut h = vec![1, (n >> 16) as u8, (n >> 8) as u8, n as u8];
        h.extend_from_slice(body);
        h
    }

    /// The handshake message in records of at most `chunk` bytes each.
    pub(crate) fn records(msg: &[u8], chunk: usize) -> Vec<u8> {
        let mut out = Vec::new();
        for part in msg.chunks(chunk) {
            out.extend_from_slice(&[22, 3, 1]);
            out.extend_from_slice(&u16be(part.len()));
            out.extend_from_slice(part);
        }
        out
    }

    pub(crate) fn hello_for(name: &[u8]) -> Vec<u8> {
        let mut exts = ext(10, &[0, 2, 0, 29]); // supported_groups first, so the name is not the first extension
        exts.extend(sni_ext(&[(0, name)]));
        exts.extend(ext(16, &[0, 3, 2, b'h', b'2'])); // ALPN: read past, never decided on
        records(&handshake(&body(Some(&exts))), 1 << 14)
    }

    /// A fake `platformd` on a Unix socket in a private directory that answers every call with `status`;
    /// the socket's path and the calls it counted.
    pub(crate) fn manager(tag: &str, status: u16) -> (PathBuf, std::sync::Arc<AtomicUsize>) {
        manager_with(
            tag,
            std::sync::Arc::new(std::sync::atomic::AtomicU16::new(status)),
        )
    }

    /// [`manager`] answering with what `status` holds at each call, so a test can change the answer.
    pub(crate) fn manager_with(
        tag: &str,
        status: std::sync::Arc<std::sync::atomic::AtomicU16>,
    ) -> (PathBuf, std::sync::Arc<AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let path = test_dir(tag).join("m.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let calls = std::sync::Arc::new(AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&calls);
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                counted.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 2048];
                let _n = socket.read(&mut buf).await.unwrap();
                let status = status.load(Ordering::SeqCst);
                let text = format!("HTTP/1.1 {status} X\r\ncontent-length: 0\r\n\r\n");
                socket.write_all(text.as_bytes()).await.unwrap();
            }
        });
        (path, calls)
    }
}
