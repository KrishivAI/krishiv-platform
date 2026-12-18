// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The form of a frame: a 4-byte big-endian length, one kind byte, the payload. The length counts the kind byte and
//! the payload.

/// Bytes before the kind byte: the length.
pub const HEADER_LEN: usize = 4;

/// Why bytes are not a frame. Every one of them ends the connection: after it, where the next frame starts is not
/// known.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FrameError {
    /// The length says the frame is larger than this set of frames allows. Known from the first four bytes, so the
    /// reader never buffers what it will refuse.
    #[error("a frame of {len} bytes is over the limit of {max}")]
    TooLarge {
        /// The length the frame claims, or has when it is being encoded.
        len: usize,
        /// The limit.
        max: usize,
    },
    /// The length is 0: there is no kind byte.
    #[error("an empty frame")]
    Empty,
    /// The kind belongs to another set of frames: a content operation on the control channel, an operation on the
    /// data channel that only the control channel has, or a reply where a request is due.
    #[error("frame kind {0:#04x} does not belong on this side of this channel")]
    WrongChannel(u8),
    /// The kind is none this version knows.
    #[error("unknown frame kind {0:#04x}")]
    UnknownKind(u8),
    /// The payload does not read as the kind's. The text names the place, never the payload.
    #[error("malformed payload of frame kind {kind:#04x} at line {line} column {column}")]
    Malformed {
        /// The frame's kind.
        kind: u8,
        /// Where reading stopped; 0 for a kind that carries no payload.
        line: usize,
        /// See `line`.
        column: usize,
    },
    /// A value that cannot be written (encoding only).
    #[error("the frame cannot be encoded")]
    Unencodable,
}

impl FrameError {
    pub(crate) fn malformed(kind: u8, e: &serde_json::Error) -> Self {
        // Never `e` itself: serde_json's text can quote the input, and a payload can hold a token.
        Self::Malformed {
            kind,
            line: e.line(),
            column: e.column(),
        }
    }
}

/// One set of frames: what one side of one channel may send.
pub trait ChannelFrame: Sized {
    /// The kind bytes of this set are in this range, and of no other set.
    const KINDS: std::ops::RangeInclusive<u8>;

    /// The largest length (kind byte and payload) a frame of this set may have.
    const MAX_LEN: usize;

    /// The frame's kind byte.
    fn kind(&self) -> u8;

    /// The frame's payload.
    ///
    /// # Errors
    /// [`FrameError::Unencodable`].
    fn payload(&self) -> Result<Vec<u8>, FrameError>;

    /// The frame of this kind with this payload.
    ///
    /// # Errors
    /// [`FrameError::UnknownKind`] or [`FrameError::Malformed`].
    fn read(kind: u8, payload: &[u8]) -> Result<Self, FrameError>;
}

/// The kind bytes of the four sets, so a frame of another set is told from one nobody knows.
const ASSIGNED: std::ops::RangeInclusive<u8> = 0x01..=0x7f;

/// The bytes of `frame`.
///
/// # Errors
/// [`FrameError::TooLarge`] when it is over its set's limit, or [`FrameError::Unencodable`].
pub fn encode<F: ChannelFrame>(frame: &F) -> Result<Vec<u8>, FrameError> {
    let payload = frame.payload()?;
    let len = payload.len().saturating_add(1);
    let too_large = FrameError::TooLarge {
        len,
        max: F::MAX_LEN,
    };
    if len > F::MAX_LEN {
        return Err(too_large);
    }
    let header = u32::try_from(len).map_err(|_| too_large)?;
    let mut out = Vec::with_capacity(HEADER_LEN + len);
    out.extend_from_slice(&header.to_be_bytes());
    out.push(frame.kind());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// The first frame of `buffer` and the bytes it took, or `None` when the buffer does not hold all of it yet.
///
/// # Errors
/// Any [`FrameError`] but `Unencodable`. The length and the kind are checked as soon as they are there, before the
/// payload has arrived.
pub fn decode<F: ChannelFrame>(buffer: &[u8]) -> Result<Option<(F, usize)>, FrameError> {
    let Some((header, rest)) = buffer.split_first_chunk::<HEADER_LEN>() else {
        return Ok(None);
    };
    let len = usize::try_from(u32::from_be_bytes(*header)).unwrap_or(usize::MAX);
    if len > F::MAX_LEN {
        return Err(FrameError::TooLarge {
            len,
            max: F::MAX_LEN,
        });
    }
    if len == 0 {
        return Err(FrameError::Empty);
    }
    let Some(&kind) = rest.first() else {
        return Ok(None);
    };
    if !F::KINDS.contains(&kind) {
        return Err(if ASSIGNED.contains(&kind) {
            FrameError::WrongChannel(kind)
        } else {
            FrameError::UnknownKind(kind)
        });
    }
    let Some(payload) = rest.get(1..len) else {
        return Ok(None);
    };
    Ok(Some((F::read(kind, payload)?, HEADER_LEN + len)))
}
