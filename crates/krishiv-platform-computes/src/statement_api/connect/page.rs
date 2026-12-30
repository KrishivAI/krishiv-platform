// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Reading result pages from a Spark Connect stream.

use super::*;

/// How many times one page read attaches again after a stream ended early or was taken over.
const PAGE_ATTACHES: u32 = 4;

/// The engine responses one page reads at most once it has rows (the last may pass it): under the engine's
/// 10 MiB retry buffer, with room for what the engine sends ahead of a reader, so the last page read can be read
/// again.
pub const PAGE_RESPONSE_BUDGET: usize = 4 << 20;

/// How long one page read waits in all for the engine's responses (a running statement's next batch) before it
/// answers the rows it has, maybe none, with the next page at the same place. A finished result is all held, so its
/// read never waits that long.
pub const PAGE_WAIT: Duration = Duration::from_secs(5);

/// What a page read answers for `e`, when the engine no longer holds the result or the position asked for.
fn result_gone(e: &EngineError) -> Option<PageRead> {
    if e.is("INVALID_CURSOR.POSITION_NOT_AVAILABLE") {
        Some(PageRead::PositionGone)
    } else if e.is("INVALID_HANDLE") || e.is("INVALID_CURSOR.POSITION_NOT_FOUND") {
        Some(PageRead::Gone)
    } else {
        None
    }
}

impl ConnectEngine {
    pub(super) async fn page_inner(
        &self,
        target: &Target,
        cursor: Option<&str>,
        known: Option<&ResultTypes>,
        limits: PageLimits,
    ) -> Result<PageRead, NoAnswer> {
        let start = match cursor {
            None => PageCursor {
                after: None,
                skip: 0,
            },
            Some(token) => match PageCursor::parse(token) {
                Some(c) => c,
                None => return Ok(PageRead::Gone),
            },
        };
        let client = self.client(target)?;
        let page_wait = self.0.page_wait.min(limits.wait);
        // A read is a use: the result's life counts from it.
        self.keep(target);
        let owned = self.owned(target);
        let mut last = start.after;
        let mut skip = start.skip;
        let mut filling = Filling::default();
        let mut read_bytes = 0usize;
        let mut attaches = 0;
        // Only the time spent waiting for the engine counts, not converting what it sent.
        let mut waited = Duration::ZERO;
        // The result's schema comes once, in its first response: read here only by a page that starts there.
        let mut read_types: Option<ResultTypes> = None;
        let page = |filling: Filling, next: Option<PageCursor>, types: Option<ResultTypes>| {
            Ok(PageRead::Page(Page {
                columns: filling.columns.unwrap_or_default(),
                rows: filling.rows,
                next_cursor: next.map(|c| c.token()),
                oversized_row: filling.oversized_row,
                arrow: filling.arrow,
                types,
            }))
        };
        'attach: loop {
            attaches += 1;
            let attach = client.reattach(owned.ids(), last.as_deref());
            let attached = if attaches == 1 {
                // The first attach is the read itself: the caller's bound ends it, and that is no answer.
                attach.await
            } else {
                // A later one takes from the page's wait, so a slow engine cannot hold back the rows it has sent.
                let patience = filling.patience(limits, page_wait.saturating_sub(waited));
                let asked = Instant::now();
                let attached = tokio::time::timeout(patience, attach).await;
                waited += asked.elapsed();
                let Ok(attached) = attached else {
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                };
                attached
            };
            let mut stream = match attached {
                Ok(stream) => stream,
                Err(CallError::Engine(e)) => match stream_error(&e, attaches)? {
                    Some(answer) => return Ok(answer),
                    None => continue 'attach,
                },
                Err(e) => return Err(no_answer(e)),
            };
            loop {
                // A full page waits for nothing more: it takes only a response the stream already has (the end of
                // the result, so a last page names no next one).
                let patience = filling.patience(limits, page_wait.saturating_sub(waited));
                let asked = Instant::now();
                let message = tokio::time::timeout(patience, stream.message()).await;
                waited += asked.elapsed();
                let Ok(message) = message else {
                    // Nothing more yet: the rows so far, the next page from here.
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                };
                let response = match message {
                    Ok(Some(r)) => r,
                    Ok(None) if attaches < PAGE_ATTACHES => continue 'attach,
                    Ok(None) => {
                        return Err(NoAnswer(
                            "the engine ended the result's stream before its end".into(),
                        ));
                    }
                    Err(status) => match CallError::from(status) {
                        CallError::Engine(e) => match stream_error(&e, attaches)? {
                            Some(answer) => return Ok(answer),
                            None => continue 'attach,
                        },
                        e => return Err(no_answer(e)),
                    },
                };
                if response.result_complete.is_some() {
                    return page(filling, None, read_types);
                }
                if !filling.rows.is_empty() && read_bytes >= PAGE_RESPONSE_BUDGET {
                    let next = PageCursor {
                        after: last.clone(),
                        skip: 0,
                    };
                    return page(filling, Some(next), read_types);
                }
                read_bytes = read_bytes.saturating_add(response.size());
                if let Some(schema) = &response.schema {
                    read_types = Some(ResultTypes::of(schema));
                }
                let Some(batch) = response.arrow_batch else {
                    last = Some(response.response_id);
                    continue;
                };
                if filling.full(limits) && batch.row_count > 0 {
                    // A full page reads only to see whether the result ends here: a batch with rows is the next
                    // page's, not decoded for this one (a batch that says it has none is decoded, as any other).
                    let next = PageCursor {
                        after: last.clone(),
                        skip,
                    };
                    return page(filling, Some(next), read_types);
                }
                // Decoding and converting rows is CPU work: off the async workers.
                let types = read_types.clone().or_else(|| known.cloned());
                let mut taking = std::mem::take(&mut filling);
                let (taken, stop) = tokio::task::spawn_blocking(move || {
                    let stop = taking.take(&batch.data, types.as_ref(), skip, limits);
                    (taking, stop)
                })
                .await
                .map_err(|e| {
                    NoAnswer(
                        Cause::new("a page's conversion did not finish: ")
                            .length_of(&e.to_string()),
                    )
                })?;
                filling = taken;
                match stop {
                    Err(e) => return row_failed(e),
                    Ok(Some(Stop::TooLarge(bytes))) => return Ok(PageRead::RowTooLarge { bytes }),
                    Ok(Some(Stop::Full(k))) => {
                        let next = PageCursor {
                            after: last.clone(),
                            skip: k,
                        };
                        return page(filling, Some(next), read_types);
                    }
                    Ok(None) => {}
                }
                last = Some(response.response_id);
                skip = 0;
            }
        }
    }
}

/// What an engine error met while reading a page answers; `Ok(None)`: attach again (the stream was taken over,
/// and attaches are left), no answer once they are not. A result the engine no longer holds is gone; any other
/// error of the engine's is the operation's own (it failed or was cancelled while its pages were read):
/// [`PageRead::Ended`], so the route asks the operation's end, never "no answer".
fn stream_error(e: &EngineError, attaches: u32) -> Result<Option<PageRead>, NoAnswer> {
    if let Some(gone) = result_gone(e) {
        return Ok(Some(gone));
    }
    if e.is("INVALID_CURSOR.DISCONNECTED") {
        return if attaches < PAGE_ATTACHES {
            Ok(None)
        } else {
            Err(NoAnswer(
                "the result's stream was taken over at every attach".into(),
            ))
        };
    }
    Ok(Some(PageRead::Ended(
        e.class
            .clone()
            .unwrap_or_else(|| format!("gRPC {:?}", e.code)),
    )))
}

/// A page as it fills: its columns (the first batch's), rows, their bytes, and whether its one row is over the
/// page's bytes.
#[derive(Debug, Default)]
pub(super) struct Filling {
    pub(super) columns: Option<Vec<super::engine::Column>>,
    pub(super) rows: Vec<Vec<serde_json::Value>>,
    pub(super) bytes: u64,
    pub(super) oversized_row: bool,
    /// The same rows as record batches ([`Page::arrow`]).
    pub(super) arrow: Vec<RecordBatch>,
}

/// Where [`Filling::take`] stopped inside a batch.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Stop {
    /// The page is full before row `k` of the batch: the next page starts there.
    Full(usize),
    /// The page's first row is over the row limit.
    TooLarge(u64),
}

impl Filling {
    /// No row fits any more, not even the smallest of these columns.
    pub(super) fn full(&self, limits: PageLimits) -> bool {
        !self.fits(self.smallest_row(), limits)
    }

    /// Whether a row of `size` bytes fits: under the row cap, and within the bytes unless it is the first.
    fn fits(&self, size: u64, limits: PageLimits) -> bool {
        self.rows.len() < usize::try_from(limits.rows).unwrap_or(usize::MAX)
            && (self.rows.is_empty() || self.bytes.saturating_add(size) <= limits.bytes)
    }

    /// The fewest bytes a row of these columns takes as JSON: the brackets, a byte a value, the commas between.
    fn smallest_row(&self) -> u64 {
        let columns = self.columns.as_ref().map_or(0, Vec::len);
        let columns = u64::try_from(columns).unwrap_or(u64::MAX);
        columns
            .saturating_mul(2)
            .saturating_sub(1)
            .saturating_add(2)
    }

    /// How long the page still waits for the engine, `left` of its wait: a full one waits for nothing.
    fn patience(&self, limits: PageLimits, left: Duration) -> Duration {
        if self.full(limits) {
            Duration::ZERO
        } else {
            left
        }
    }

    /// Converts the batch's rows from `skip` on until the page is full; rows before the skip and after the page
    /// cost nothing, however many the batch has. `Some` where it stopped inside the batch.
    pub(super) fn take(
        &mut self,
        data: &[u8],
        types: Option<&ResultTypes>,
        skip: usize,
        limits: PageLimits,
    ) -> Result<Option<Stop>, RowError> {
        let mut decoded = rows::decode(data, types)?;
        let end = decoded.len();
        self.columns
            .get_or_insert(std::mem::take(&mut decoded.columns));
        let before = self.rows.len();
        let stop = self.take_rows(&decoded, skip..end, limits)?;
        let taken = self.rows.len() - before;
        // An empty batch only where nothing is kept yet: the schema of a result without rows.
        if taken > 0 || self.arrow.is_empty() {
            self.arrow.retain(|b| b.num_rows() > 0);
            self.arrow.extend(decoded.slice(skip, skip + taken));
        }
        Ok(stop)
    }

    /// Converts the `rows` of `decoded` until the page is full, as [`Filling::take`] says.
    fn take_rows(
        &mut self,
        decoded: &rows::Batch,
        rows: std::ops::Range<usize>,
        limits: PageLimits,
    ) -> Result<Option<Stop>, RowError> {
        for k in rows {
            // Before the conversion: a row the page cannot take is the next page's, and so is its error.
            if self.full(limits) {
                return Ok(Some(Stop::Full(k)));
            }
            let Some(converted) = decoded.row(k) else {
                break;
            };
            let (row, size) = converted?;
            if size > limits.row_bytes {
                return Ok(Some(if self.rows.is_empty() {
                    Stop::TooLarge(size)
                } else {
                    Stop::Full(k)
                }));
            }
            if !self.fits(size, limits) {
                return Ok(Some(Stop::Full(k)));
            }
            self.oversized_row = size > limits.bytes;
            self.bytes = self.bytes.saturating_add(size);
            self.rows.push(row);
        }
        Ok(None)
    }
}

/// A row the page cannot show is a definite answer naming its type; a batch that does not read is no answer.
fn row_failed(e: RowError) -> Result<PageRead, NoAnswer> {
    match e {
        RowError::NotShown(what) => Ok(PageRead::NotShown(what)),
        RowError::Broken(cause) => Err(NoAnswer(cause)),
    }
}
