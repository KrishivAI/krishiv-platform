// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The output of a task's sandbox in the log of its attempt.
//!
//! The sandbox manager reads the output from its backend and puts it here piece by piece, a piece as one chunk. The
//! last line of a piece says the place in the output it ends at, so a chunk is stored together with how far it goes:
//! after a crash the next manager goes on behind it, and no line is stored twice. The runner of the task adds its
//! closing line when the sandbox is gone. Output that comes behind such a line says where the line is, so it is found
//! from the log's end however much output follows it.

use jiff::Timestamp;
use krishiv_platform_sandbox_backend::{KeptOutput, OutputPiece, OutputPlace};
use serde::{Deserialize, Serialize};

use crate::task_log::{self, LOG_BYTES, LogKey, LogStore, LogStoreError, TOO_LARGE, Wrote};

/// What the log says where output is missing.
const LOST: &str = "output before this line was dropped before it could be stored";

#[derive(Serialize)]
struct Printed<'a> {
    time: String,
    source: &'static str,
    level: &'static str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    place: Option<&'a OutputPlace>,
    /// Beside a place: [`KeptOutput::closed_at`].
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_at: Option<u64>,
}

/// What [`end_of`] looks for in a line.
#[derive(Deserialize)]
struct Stored {
    source: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    place: Option<OutputPlace>,
    #[serde(default)]
    closed_at: Option<u64>,
    /// The platform says with it how the attempt ended.
    #[serde(default)]
    closing: bool,
}

/// How far the output is stored in the log of `key`.
///
/// # Errors
/// The store's.
pub async fn end_of(store: &dyn LogStore, key: &LogKey) -> Result<KeptOutput, LogStoreError> {
    let chunks = store.chunks(key).await?;
    let mut end = KeptOutput {
        at: task_log::length(&chunks),
        ..KeptOutput::default()
    };
    end.full = end.at >= LOG_BYTES;
    // The last chunk, but for what the platform wrote behind it.
    for chunk in chunks.iter().rev() {
        let body = store.read(key, chunk.start).await?;
        for line in body.rsplit(|byte| *byte == b'\n') {
            let Ok(line) = serde_json::from_slice::<Stored>(line) else {
                continue;
            };
            end.full |= line.source == "platform" && line.message == TOO_LARGE;
            if line.source == "platform" && line.closing {
                end.closed_at = end.closed_at.or(Some(chunk.start));
            }
            if line.place.is_some() {
                end.place = line.place;
                end.closed_at = end.closed_at.or(line.closed_at);
                return Ok(end);
            }
        }
    }
    Ok(end)
}

/// Stores `piece`, the output after `from`, and says how far it is stored then. `None` when the log does not end at
/// `from`: another chunk is there, and nothing was stored.
///
/// # Errors
/// The store's; the piece may be stored or not, and [`end_of`] tells.
pub async fn append(
    store: &dyn LogStore,
    key: &LogKey,
    from: &KeptOutput,
    piece: &OutputPiece,
) -> Result<Option<KeptOutput>, LogStoreError> {
    let mut body = lines(piece, from.closed_at);
    let mut next = KeptOutput {
        at: from.at,
        place: Some(piece.next.clone()),
        closed_at: from.closed_at,
        full: false,
    };
    if from.full || from.at + size(&body) > LOG_BYTES {
        next.full = true;
        next.place.clone_from(&from.place);
        if from.full || from.at >= LOG_BYTES {
            return Ok(Some(next));
        }
        body = line(None, "platform", "error", TOO_LARGE, None, None);
    }
    next.at += size(&body);
    match store.write(key, from.at, body).await? {
        Wrote::Written => Ok(Some(next)),
        Wrote::Exists => Ok(None),
    }
}

fn size(body: &[u8]) -> u64 {
    body.len() as u64
}

fn lines(piece: &OutputPiece, closed_at: Option<u64>) -> Vec<u8> {
    let mut body = Vec::new();
    if piece.lost {
        let place = piece.lines.is_empty().then_some(&piece.next);
        body.extend(line(None, "platform", "error", LOST, place, closed_at));
    }
    let last = piece.lines.len().saturating_sub(1);
    for (n, printed) in piece.lines.iter().enumerate() {
        let message = String::from_utf8_lossy(&printed.text);
        let place = (n == last).then_some(&piece.next);
        body.extend(line(printed.at, "task", "info", &message, place, closed_at));
    }
    body
}

fn line(
    at: Option<Timestamp>,
    source: &'static str,
    level: &'static str,
    message: &str,
    place: Option<&OutputPlace>,
    closed_at: Option<u64>,
) -> Vec<u8> {
    let printed = Printed {
        time: at.unwrap_or_else(Timestamp::now).to_string(),
        source,
        level,
        message,
        place,
        closed_at: place.and(closed_at),
    };
    // Strings only: nothing in it can fail to serialize.
    let mut text = serde_json::to_vec(&printed).unwrap_or_default();
    text.push(b'\n');
    text
}

#[cfg(test)]
mod tests;
