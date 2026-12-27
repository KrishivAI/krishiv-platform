// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! The rows of a shared result: the catalog's `POST /result-shares` over the computes' statements.
//!
//! The catalog and the compute modules do not know each other. This one reads the sharer's own statement as its
//! result route does, page by page, so the copy holds what the sharer sees and nothing more.

use jiff::Timestamp;
use krishiv_platform_api::HttpError;
use krishiv_platform_catalog::result_shares::source::{ShareSource, Sharer, SourcePage};
use krishiv_platform_catalog::table_loads::runner::Answer;
use krishiv_platform_computes::statement_api::{StatementApi, share_page, share_source};
use krishiv_platform_computes::statements::Owner;
use krishiv_platform_types::log::Cause;
use krishiv_platform_types::{ApiError, ErrorCode};
use uuid::Uuid;

/// The [`ShareSource`] over the statement routes' state.
#[derive(Debug, Clone)]
pub(crate) struct StatementShares {
    api: StatementApi,
}

impl StatementShares {
    /// Over `api`, the one the statement routes answer from: its sessions hold the rows.
    #[must_use]
    pub(crate) const fn new(api: StatementApi) -> Self {
        Self { api }
    }
}

const fn owner(sharer: Sharer) -> Owner {
    Owner {
        org_id: sharer.org_id,
        workspace_id: sharer.workspace_id,
        principal: sharer.principal,
    }
}

fn unwritten() -> HttpError {
    HttpError(
        ApiError::new(ErrorCode::Internal, "The result's page could not be kept.")
            .with_cause(Cause::new("a result's page could not be written as JSON")),
    )
}

impl ShareSource for StatementShares {
    fn ran_at(
        &self,
        sharer: Sharer,
        statement: Uuid,
    ) -> Answer<'_, Result<Option<Timestamp>, HttpError>> {
        Box::pin(async move { share_source(&self.api, &owner(sharer), statement).await })
    }

    fn page(
        &self,
        sharer: Sharer,
        statement: Uuid,
        token: Option<String>,
    ) -> Answer<'_, Result<SourcePage, HttpError>> {
        Box::pin(async move {
            let mut page = share_page(&self.api, &owner(sharer), statement, token).await?;
            // The token names a place in the statement's result, which the share outlives.
            let next = page.next_page_token.take();
            Ok(SourcePage {
                body: serde_json::to_vec(&page).map_err(|_| unwritten())?,
                columns: serde_json::to_value(&page.columns).map_err(|_| unwritten())?,
                rows: page.rows.len() as u64,
                next,
                oversized: page.oversized_row,
            })
        })
    }
}
