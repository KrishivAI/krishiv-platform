// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A bound on the time a client takes to read an answer.
//!
//! The frame's deadline ends when an answer starts. Without this bound a client that asks for a large notebook and
//! does not read it would keep the notebook in memory and its connection open for as long as it likes.

use std::io::{self, IoSlice};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::rt::{Read, ReadBufCursor, Write};
use tokio::time::{Sleep, sleep};

/// A connection on which everything written must be taken within `limit`, counted from the first write after the last
/// completed flush.
pub(crate) struct SendLimit<T> {
    inner: T,
    limit: Duration,
    running: Option<Pin<Box<Sleep>>>,
}

impl<T> SendLimit<T> {
    pub(crate) const fn new(inner: T, limit: Duration) -> Self {
        Self {
            inner,
            limit,
            running: None,
        }
    }

    /// Starts the time if it is not running; an error when it is over.
    fn check(&mut self, cx: &mut Context<'_>) -> io::Result<()> {
        let limit = self.limit;
        let running = self.running.get_or_insert_with(|| Box::pin(sleep(limit)));
        match running.as_mut().poll(cx) {
            Poll::Ready(()) => Err(io::ErrorKind::TimedOut.into()),
            Poll::Pending => Ok(()),
        }
    }
}

impl<T: Read + Unpin> Read for SendLimit<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: Write + Unpin> Write for SendLimit<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.check(cx)?;
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let flushed = Pin::new(&mut self.inner).poll_flush(cx);
        if flushed.is_ready() {
            self.running = None;
        } else if self.running.is_some() {
            self.check(cx)?;
        }
        flushed
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::expect_used, reason = "tests")]

    use std::future::poll_fn;

    use hyper_util::rt::TokioIo;
    use tokio::io::AsyncReadExt as _;
    use tokio::time::Instant;

    use super::*;

    async fn write_all<T: Write + Unpin>(io: &mut T, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let n = poll_fn(|cx| Pin::new(&mut *io).poll_write(cx, bytes)).await?;
            bytes = bytes.get(n..).expect("at most all of it");
        }
        poll_fn(|cx| Pin::new(&mut *io).poll_flush(cx)).await
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_does_not_read_ends_the_write() {
        let (near, _far) = tokio::io::duplex(8);
        let mut io = SendLimit::new(TokioIo::new(near), Duration::from_secs(5));
        let start = Instant::now();
        let e = write_all(&mut io, &[0; 64]).await.expect_err("too slow");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed().as_secs(), 5);
    }

    #[tokio::test(start_paused = true)]
    async fn a_trickle_does_not_extend_the_time_and_a_flush_ends_it() {
        let (near, mut far) = tokio::io::duplex(8);
        let mut io = SendLimit::new(TokioIo::new(near), Duration::from_secs(5));
        // Each answer is taken in time; the pause between them does not count.
        let reader = tokio::spawn(async move {
            let mut byte = [0; 1];
            while far.read_exact(&mut byte).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        });
        for _ in 0..3 {
            write_all(&mut io, &[0; 16]).await.expect("in time");
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
        // Four bytes a second: 64 would take 16 seconds.
        let start = Instant::now();
        let e = write_all(&mut io, &[0; 64]).await.expect_err("too slow");
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert_eq!(start.elapsed().as_secs(), 5);
        reader.abort();
    }
}
