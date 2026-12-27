// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! The copy of a statement's pages into a share's folder, in the background and one page in memory at a time.
//!
//! A copy that stops for any reason leaves its files to the sweep, the one place that removes them: a write whose
//! outcome is not known may still land after a removal here.

use std::time::Duration;

use krishiv_platform_api::HttpError;
use krishiv_platform_store::StoreError;
use krishiv_platform_store::result_shares::max_rows;
use tokio::sync::OwnedSemaphorePermit;
use tokio::time::{Instant, sleep, timeout_at};
use uuid::Uuid;

use super::files::ShareFolder;
use super::ready::{Copied, close, open};
use super::source::Sharer;
use super::{COPY_LIMIT, MAX_BYTES, MAX_ROWS, ResultShares};

/// The class of a page that can no longer be read: the result route reads forward only.
const PAGE_GONE: &str = "KRISHIV_STATEMENT_PAGE_GONE";
/// Why a share failed whose first page was gone.
const START_GONE: &str = "KRISHIV_RESULT_SHARE_START_GONE";
/// How long to wait when the statement has nothing new.
const WAIT: Duration = Duration::from_millis(200);

/// Why a copy stopped, as the share's `end_reason` keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Stopped(String);

impl Stopped {
    fn word(word: &str) -> Self {
        Self(word.to_owned())
    }

    fn source(error: &HttpError, first: bool) -> Self {
        match error.0.class() {
            Some(PAGE_GONE) if first => Self::word(START_GONE),
            Some(class) => Self(class.chars().take(255).collect()),
            None => Self::word("source_failed"),
        }
    }
}

/// One copy to make.
#[derive(Debug, Clone)]
pub(super) struct Copy {
    pub(super) sharer: Sharer,
    pub(super) statement: Uuid,
    pub(super) share: Uuid,
    pub(super) folder: ShareFolder,
}

impl ResultShares {
    /// Copies the pages, then opens the share or closes it as failed. If the database cannot be written, the row
    /// stays `copying` and the sweep closes it.
    pub(super) async fn copy(&self, copy: Copy, permit: OwnedSemaphorePermit) {
        let copied = self.pages(&copy).await;
        // Nothing is held in memory from here.
        drop(permit);
        let ended = match copied {
            Ok(copied) => self.finish(&copy, &copied).await,
            Err(stopped) => self.fail(&copy, &stopped).await,
        };
        // The row says how it ended; one that could not be written is the sweep's.
        drop(ended);
    }

    async fn pages(&self, copy: &Copy) -> Result<Copied, Stopped> {
        let deadline = Instant::now() + COPY_LIMIT;
        timeout_at(deadline, self.pages_until(copy, deadline))
            .await
            .unwrap_or_else(|_| Err(Stopped::word("timed_out")))
    }

    async fn pages_until(&self, copy: &Copy, deadline: Instant) -> Result<Copied, Stopped> {
        let most_rows = self
            .most_rows(copy.sharer)
            .await
            .map_err(|_| Stopped::word("store_failed"))?;
        let mut copied = Copied::default();
        let mut token: Option<String> = None;
        loop {
            let page = self
                .source
                .page(copy.sharer, copy.statement, token.clone())
                .await
                .map_err(|e| Stopped::source(&e, copied.pages == 0))?;
            if page.rows == 0 && page.next.is_some() && page.next == token {
                sleep(WAIT).await;
                continue;
            }
            copied.rows = copied.rows.saturating_add(page.rows);
            copied.bytes = copied.bytes.saturating_add(page.body.len() as u64);
            if page.oversized || copied.rows > most_rows || copied.bytes > MAX_BYTES {
                return Err(Stopped::word("too_large"));
            }
            if copied.pages == 0 {
                copied.columns = page.columns;
            }
            // The timeout stops a wait; this stops a write that would start late.
            if Instant::now() >= deadline {
                return Err(Stopped::word("timed_out"));
            }
            copied.pages += 1;
            self.files
                .write(&copy.folder, copied.pages, page.body)
                .await
                .map_err(|_| Stopped::word("storage_failed"))?;
            match page.next {
                Some(next) => token = Some(next),
                None => return Ok(copied),
            }
        }
    }

    async fn most_rows(&self, sharer: Sharer) -> Result<u64, StoreError> {
        let mut tx = self
            .store
            .workspace(sharer.org_id, sharer.workspace_id)
            .await?;
        let set = max_rows(&mut tx).await?;
        tx.commit().await?;
        Ok(set.map_or(MAX_ROWS, |rows| {
            u64::try_from(rows).unwrap_or(0).min(MAX_ROWS)
        }))
    }

    async fn finish(&self, copy: &Copy, copied: &Copied) -> Result<(), StoreError> {
        let mut tx = self
            .store
            .workspace(copy.sharer.org_id, copy.sharer.workspace_id)
            .await?;
        open(&mut tx, copy.sharer, copy.share, copied, self.clock.now()).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn fail(&self, copy: &Copy, stopped: &Stopped) -> Result<(), StoreError> {
        let mut tx = self
            .store
            .workspace(copy.sharer.org_id, copy.sharer.workspace_id)
            .await?;
        let how = ("failed", stopped.0.as_str());
        close(&mut tx, copy.sharer, copy.share, how, self.clock.now()).await?;
        tx.commit().await?;
        Ok(())
    }
}
