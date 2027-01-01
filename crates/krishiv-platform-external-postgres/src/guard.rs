// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The stream between the socket (or TLS) and the driver.
//!
//! **Until the sign-in is over** it holds the server's bytes back and gives the driver whole messages only, each one
//! checked first. The only exchange that passes is SCRAM's, in its order: SASL, continue, final, OK. An error
//! message passes at any point, because the driver answers one with nothing. Whatever else comes ends the connection.
//! **After it** the bytes go straight through, and only each message's announced length is checked, because the
//! driver keeps a message in memory until it is whole.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::error::{Asked, ConnectError};

/// The longest message before the sign-in is over. A SCRAM message or an error is far shorter.
const SIGN_IN_LIMIT: usize = 64 * 1024;

/// The most password rounds (SCRAM's `i=`) done for a server, which chooses the number. The driver does them all at
/// once without giving the thread back, so no timeout ends them. Postgres asks for 4,096 unless `scram_iterations` is
/// raised; this many is well under a second, and the driver's own limit too.
const MAX_ROUNDS: u64 = 100_000;

/// The fewest rounds a password is hashed for: PostgreSQL's own default and RFC 7677's minimum. With fewer, whoever
/// answers in the server's place gets a proof that is cheap to guess the password from.
const MIN_ROUNDS: u64 = 4_096;

/// A message's type byte and its length, which counts itself.
const HEADER: usize = 5;

/// What the server may send next, apart from an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Sasl,
    Continue,
    Final,
    Ok,
    SignedIn,
}

/// A stream that lets only a SCRAM sign-in through to its reader.
#[derive(Debug)]
pub struct Guard<S> {
    inner: S,
    step: Step,
    /// Bytes read and not yet given to the driver.
    held: Vec<u8>,
    /// How many of `held`, from its start, may be given.
    checked: usize,
    lengths: Lengths,
}

impl<S> Guard<S> {
    /// A guard on `inner`, which has not carried the startup message yet. A message after the sign-in may announce
    /// up to `max_message` bytes.
    pub fn new(inner: S, max_message: usize) -> Self {
        Self {
            inner,
            step: Step::Sasl,
            held: Vec::new(),
            checked: 0,
            lengths: Lengths::new(max_message),
        }
    }

    /// The stream inside.
    pub fn get_ref(&self) -> &S {
        &self.inner
    }

    /// Looks at the first message held. True when some of `held` may be given to the driver.
    fn check_held(&mut self) -> Result<bool, ConnectError> {
        if self.step == Step::SignedIn {
            self.lengths.pass(&self.held)?;
            self.checked = self.held.len();
            return Ok(self.checked > 0);
        }
        let Some((kind, length)) = header(&self.held) else {
            return Ok(false);
        };
        if length > SIGN_IN_LIMIT {
            return Err(ConnectError::MessageTooLarge {
                length,
                limit: SIGN_IN_LIMIT,
            });
        }
        if length < 4 {
            return Err(ConnectError::SignIn);
        }
        // The type decides alone where it can: a refusal does not wait for the rest of the message.
        match kind {
            b'E' => {}
            b'R' => {
                // Too short for a code: the bytes behind it are the next message's.
                if length < 8 {
                    return Err(ConnectError::SignIn);
                }
                let Some(code) = self.held.get(HEADER..HEADER + 4) else {
                    return Ok(false);
                };
                let code = code.iter().fold(0, |n, b| (n << 8) | u32::from(*b));
                let next = self.step.after(code)?;
                if self.held.len() > length {
                    if next == Step::Final {
                        check_rounds(&self.held[HEADER + 4..=length])?;
                    }
                    self.step = next;
                }
            }
            _ => return Err(ConnectError::SignIn),
        }
        if self.held.len() <= length {
            return Ok(false);
        }
        self.checked = length + 1;
        Ok(true)
    }
}

impl Step {
    /// The step after an authentication message with `code`.
    fn after(self, code: u32) -> Result<Self, ConnectError> {
        match (self, code) {
            (Self::Sasl, 10) => Ok(Self::Continue),
            (Self::Continue, 11) => Ok(Self::Final),
            (Self::Final, 12) => Ok(Self::Ok),
            (Self::Ok, 0) => Ok(Self::SignedIn),
            // Out of order. An OK before the end of the exchange is no `trust`: the server began SCRAM.
            (_, 10..=12) | (Self::Continue | Self::Final, 0) => Err(ConnectError::SignIn),
            (_, code) => Err(ConnectError::MethodRefused(match code {
                0 => Asked::Nothing,
                3 => Asked::Cleartext,
                5 => Asked::Md5,
                2 | 7 | 8 | 9 => Asked::Kerberos,
                other => Asked::Other(other),
            })),
        }
    }
}

/// Checks the server's first SCRAM message, `r=<nonce>,s=<salt>,i=<rounds>`, for a count from [`MIN_ROUNDS`] to
/// [`MAX_ROUNDS`].
fn check_rounds(body: &[u8]) -> Result<(), ConnectError> {
    let mut parts = body.split(|b| *b == b',');
    let (Some(_), Some(_), Some([b'i', b'=', digits @ ..]), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(ConnectError::SignIn);
    };
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(ConnectError::SignIn);
    }
    let rounds = digits.iter().fold(0_u64, |n, d| {
        n.saturating_mul(10).saturating_add(u64::from(d - b'0'))
    });
    match rounds {
        0 => Err(ConnectError::SignIn),
        1..MIN_ROUNDS => Err(ConnectError::TooFewRounds {
            rounds,
            limit: MIN_ROUNDS,
        }),
        MIN_ROUNDS..=MAX_ROUNDS => Ok(()),
        _ => Err(ConnectError::TooManyRounds {
            rounds,
            limit: MAX_ROUNDS,
        }),
    }
}

/// The type and the announced length of the message at the start of `bytes`.
fn header(bytes: &[u8]) -> Option<(u8, usize)> {
    let (&[kind, a, b, c, d], _) = bytes.split_first_chunk::<HEADER>()?;
    Some((kind, u32::from_be_bytes([a, b, c, d]) as usize))
}

/// Follows the messages in a stream by their headers, which may be split anywhere.
#[derive(Debug)]
struct Lengths {
    limit: usize,
    /// What has arrived of the next header.
    head: [u8; HEADER],
    have: usize,
    /// What is still to come of the current message.
    body: usize,
}

impl Lengths {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            head: [0; HEADER],
            have: 0,
            body: 0,
        }
    }

    /// Takes the next bytes of the stream; fails at a length over the limit or one no message has.
    fn pass(&mut self, mut bytes: &[u8]) -> Result<(), ConnectError> {
        while !bytes.is_empty() {
            let skip = self.body.min(bytes.len());
            self.body -= skip;
            bytes = &bytes[skip..];
            let take = (HEADER - self.have).min(bytes.len());
            self.head[self.have..self.have + take].copy_from_slice(&bytes[..take]);
            self.have += take;
            bytes = &bytes[take..];
            if self.have < HEADER {
                return Ok(());
            }
            self.have = 0;
            let length = header(&self.head).map_or(0, |(_, length)| length);
            if length > self.limit {
                return Err(ConnectError::MessageTooLarge {
                    length,
                    limit: self.limit,
                });
            }
            self.body = length.checked_sub(4).ok_or(ConnectError::BrokenMessage)?;
        }
        Ok(())
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Guard<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        out: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        loop {
            if this.checked > 0 {
                let n = this.checked.min(out.remaining());
                out.put_slice(&this.held[..n]);
                this.held.drain(..n);
                this.checked -= n;
                return Poll::Ready(Ok(()));
            }
            if this.step == Step::SignedIn && this.held.is_empty() {
                let before = out.filled().len();
                ready!(Pin::new(&mut this.inner).poll_read(cx, out))?;
                this.lengths.pass(&out.filled()[before..])?;
                return Poll::Ready(Ok(()));
            }
            if this.check_held()? {
                continue;
            }
            let mut chunk = [0; 4096];
            let mut chunk = ReadBuf::new(&mut chunk);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut chunk))?;
            if chunk.filled().is_empty() {
                // The end: a part of a message is never given.
                return Poll::Ready(Ok(()));
            }
            this.held.extend_from_slice(chunk.filled());
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guard<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On the guard itself: the driver refuses most of these too, so a whole sign-in cannot tell who did it.
    #[test]
    fn password_rounds_are_read_from_exactly_one_form() {
        for body in ["r=x,s=AAAA,i=4096", "r=x,s=AAAA,i=100000"] {
            assert_eq!(check_rounds(body.as_bytes()), Ok(()), "{body}");
        }
        for (body, rounds) in [("r=x,s=AAAA,i=1", 1), ("r=x,s=AAAA,i=4095", 4_095)] {
            let limit = MIN_ROUNDS;
            assert_eq!(
                check_rounds(body.as_bytes()),
                Err(ConnectError::TooFewRounds { rounds, limit }),
                "{body}"
            );
        }
        for (body, rounds) in [
            ("r=x,s=AAAA,i=100001", 100_001),
            ("r=x,s=AAAA,i=99999999999999999999999", u64::MAX),
        ] {
            let limit = MAX_ROUNDS;
            assert_eq!(
                check_rounds(body.as_bytes()),
                Err(ConnectError::TooManyRounds { rounds, limit }),
                "{body}"
            );
        }
        for body in [
            "",
            "r=x,s=AAAA",
            "r=x,s=AAAA,",
            "r=x,s=AAAA,i=",
            "r=x,s=AAAA,i=0",
            "r=x,s=AAAA,i=-1",
            "r=x,s=AAAA,i=+1",
            "r=x,s=AAAA,i=4096 ",
            "r=x,s=AAAA,n=4096",
            "r=x,s=AAAA,i=4096,i=4294967295",
            "r=x,s=AAAA,i=4096,",
        ] {
            assert_eq!(
                check_rounds(body.as_bytes()),
                Err(ConnectError::SignIn),
                "{body}"
            );
        }
    }
}
