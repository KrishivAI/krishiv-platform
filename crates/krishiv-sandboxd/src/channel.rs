// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! Frames over a byte stream.

use std::io;

use krishiv_sandbox_protocol::{
    ChannelFrame, FrameError, HEADER_LEN, Refusal, RefusalCode, decode, encode,
};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, Interest};
use tokio::net::unix::OwnedReadHalf;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// Why no more frames can be read or sent.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ChannelError {
    #[error("{0}")]
    Frame(#[from] FrameError),
    #[error("{0}")]
    Io(#[from] io::Error),
    /// The other side is gone.
    #[error("the connection is closed")]
    Closed,
}

impl ChannelError {
    /// What to answer to a frame that cannot be taken; `None` when nobody is there to read it. The text of a
    /// [`FrameError`] never holds content.
    pub(crate) fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Frame(e @ FrameError::WrongChannel(_)) => {
                Some(refusal(RefusalCode::NotAllowed, e.to_string()))
            }
            Self::Frame(e) => Some(refusal(RefusalCode::Invalid, e.to_string())),
            Self::Io(_) | Self::Closed => None,
        }
    }
}

pub(crate) fn refusal(code: RefusalCode, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

/// Reads frames. A read that is dropped half way loses nothing.
#[derive(Debug)]
pub(crate) struct Reader<R> {
    inner: R,
    buffer: Vec<u8>,
}

impl<R: AsyncRead + Unpin> Reader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            buffer: Vec::new(),
        }
    }

    async fn fill(&mut self) -> Result<(), ChannelError> {
        self.buffer.reserve(16 * 1024);
        if self.inner.read_buf(&mut self.buffer).await? == 0 {
            return Err(ChannelError::Closed);
        }
        Ok(())
    }

    /// The kind byte of the next frame, which stays to be read.
    pub(crate) async fn kind(&mut self) -> Result<u8, ChannelError> {
        loop {
            if let Some(&kind) = self.buffer.get(HEADER_LEN) {
                return Ok(kind);
            }
            self.fill().await?;
        }
    }

    pub(crate) async fn next<F: ChannelFrame>(&mut self) -> Result<F, ChannelError> {
        loop {
            if let Some((frame, used)) = decode::<F>(&self.buffer)? {
                self.buffer.drain(..used);
                return Ok(frame);
            }
            self.fill().await?;
        }
    }
}

impl Reader<OwnedReadHalf> {
    /// Whether the other side closed, also when bytes it sent before are still to be read.
    pub(crate) async fn is_closed(&self) -> bool {
        let ready = self.inner.ready(Interest::READABLE);
        // It only answers when something is there to read; an open and quiet connection says nothing.
        match tokio::time::timeout(std::time::Duration::from_millis(1), ready).await {
            Ok(Ok(ready)) => ready.is_read_closed(),
            Ok(Err(_)) => true,
            Err(_) => false,
        }
    }
}

/// Sends frames. A task owns the stream, so a sender that is dropped half way never leaves half a frame.
#[derive(Clone, Debug)]
pub(crate) struct Writer(mpsc::Sender<Out>);

#[derive(Debug)]
enum Out {
    Frame(Vec<u8>),
    /// Says that everything before it was written.
    Flushed(oneshot::Sender<()>),
}

impl Writer {
    /// The task ends when every [`Writer`] is dropped and all was written, or when the other side is gone.
    pub(crate) fn start<W: AsyncWrite + Unpin + Send + 'static>(
        mut inner: W,
    ) -> (Self, JoinHandle<()>) {
        let (tx, mut rx) = mpsc::channel::<Out>(4);
        let task = tokio::spawn(async move {
            while let Some(out) = rx.recv().await {
                match out {
                    Out::Frame(bytes) => {
                        if inner.write_all(&bytes).await.is_err() {
                            return;
                        }
                    }
                    Out::Flushed(said) => {
                        let _ = said.send(());
                    }
                }
            }
            let _ = inner.shutdown().await;
        });
        (Self(tx), task)
    }

    pub(crate) async fn send<F: ChannelFrame>(&self, frame: &F) -> Result<(), ChannelError> {
        let bytes = encode(frame)?;
        self.0
            .send(Out::Frame(bytes))
            .await
            .map_err(|_| ChannelError::Closed)
    }

    /// Waits until everything sent so far was written.
    pub(crate) async fn flushed(&self) -> Result<(), ChannelError> {
        let (tx, rx) = oneshot::channel();
        let sent = self.0.send(Out::Flushed(tx)).await;
        sent.map_err(|_| ChannelError::Closed)?;
        rx.await.map_err(|_| ChannelError::Closed)
    }

    /// Waits until a frame can be handed over at once. Whoever takes bytes from somewhere waits here first, so that
    /// being dropped loses none.
    pub(crate) async fn room(&self) -> Result<Room<'_>, ChannelError> {
        let permit = self.0.reserve().await.map_err(|_| ChannelError::Closed)?;
        Ok(Room(permit))
    }
}

/// The place of one frame.
#[derive(Debug)]
pub(crate) struct Room<'a>(mpsc::Permit<'a, Out>);

impl Room<'_> {
    pub(crate) fn send<F: ChannelFrame>(self, frame: &F) -> Result<(), ChannelError> {
        self.0.send(Out::Frame(encode(frame)?));
        Ok(())
    }
}
