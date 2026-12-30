// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI

//! Result pages and previews of a statement.

use jiff::Timestamp;

use super::*;

/// `GET /api/v1/w/{ws}/statements/{statement}/result`.
pub(in crate::statement_api) async fn result(
    State(api): State<StatementApi>,
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
    recorder: Recorder,
    ApiQuery(query): ApiQuery<ResultQuery>,
) -> Result<Response, HttpError> {
    let (owner, id) = statement_path(caught, path)?;
    // The client's token is the member's cursor as the last page answered it; the member checks it. Pages are read
    // forward: the last one may be read again, an earlier one the member dropped is `PAGE_GONE`. The row keeps the
    // newest cursor (`page_read`) as the resume point of a whole-result read (the download, a later slice), not as
    // a check of this token.
    let token = page_token(query.page_token)?;
    if let Some(format) = query.download {
        if token.is_some() {
            return Err(invalid(
                "`page_token` and `download` cannot be given together.",
            ));
        }
        return super::super::download::download(&api, &owner, id, format, recorder).await;
    }
    Ok(ApiJson(page_of(&api, &owner, id, &Origin::Console, token).await?).into_response())
}

/// `GET /api/v1/w/{ws}/table-loads/{operation}/preview`.
pub(in crate::statement_api) async fn load_preview(
    State(api): State<StatementApi>,
    caught: Caught,
    path: Result<Path<(String, String)>, PathRejection>,
    ApiQuery(query): ApiQuery<ResultQuery>,
) -> Result<ApiJson<ResultPage>, HttpError> {
    let caller = caller(caught)?;
    let missing = || HttpError(ApiError::not_found());
    let Path((ws, operation)) = path.map_err(|_| missing())?;
    let workspace: WorkspaceId = ws.parse().map_err(|_| missing())?;
    let operation: OperationId = operation.parse().map_err(|_| missing())?;
    let owner = Owner {
        org_id: caller.org_id,
        workspace_id: workspace.as_uuid(),
        principal: caller.principal_id,
    };
    let page = load_page(&api, &owner, operation.as_uuid(), query.page_token).await?;
    Ok(ApiJson(page))
}

/// The token as a caller sent it: an empty one is none, a longer one than any given is refused.
fn page_token(token: Option<String>) -> Result<Option<String>, HttpError> {
    let token = token.filter(|t| !t.is_empty());
    if token.as_ref().is_some_and(|t| t.len() > MAX_PAGE_TOKEN) {
        return Err(invalid("The page token is not one this route gave."));
    }
    Ok(token)
}

/// One page of the result of a statement of `origin`, at `token` (none: the first).
pub(in crate::statement_api) async fn page_of(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    origin: &Origin,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let row = live_row(api, owner, id, origin).await?;
    Ok(result_page(page_of_row(api, owner, row, token).await?))
}

fn result_page(page: Page) -> ResultPage {
    ResultPage {
        columns: page
            .columns
            .into_iter()
            .map(|c| ResultColumn {
                name: c.name,
                type_name: c.type_name,
                nullable: c.nullable,
            })
            .collect(),
        rows: page.rows,
        next_page_token: page.next_cursor,
        oversized_row: page.oversized_row,
        limits: ResultLimits {
            rows: CONSOLE_PAGE.rows,
            bytes: CONSOLE_PAGE.bytes,
        },
    }
}

/// One page of a statement's result as the engine gave it, at `token` (none: the first). A read is a use: the
/// result's life counts from it.
pub(in crate::statement_api) async fn read_page(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<Page, HttpError> {
    let row = console_row(api, owner, id).await?;
    page_of_row(api, owner, row, token).await
}

/// One page of the rows of the caller's own table-load preview `id`, at `token` (none: the first).
///
/// # Errors
/// As the statements' result route: `404` for any other row, a load that writes included.
pub async fn load_page(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let token = page_token(token)?;
    let row = preview_row(api, owner, id).await?;
    Ok(result_page(page_of_row(api, owner, row, token).await?))
}

/// When the caller's own console statement `id` finished, if it may be shared: it succeeded and its
/// result is still kept.
///
/// # Errors
/// `404` for any other row, `410` for an expired one, and the result route's answer for one that
/// did not succeed.
pub async fn share_source(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
) -> Result<Option<Timestamp>, HttpError> {
    Ok(shareable(api, owner, id).await?.finished_at)
}

/// One page of the rows of the caller's own succeeded console statement `id`, at `token` (none:
/// the first), for the copy a result share keeps.
///
/// # Errors
/// As [`share_source`], and as the statements' result route for the page.
pub async fn share_page(
    api: &StatementApi,
    owner: &Owner,
    id: Uuid,
    token: Option<String>,
) -> Result<ResultPage, HttpError> {
    let token = page_token(token)?;
    let row = shareable(api, owner, id).await?;
    Ok(result_page(page_of_row(api, owner, row, token).await?))
}

async fn shareable(api: &StatementApi, owner: &Owner, id: Uuid) -> Result<Statement, HttpError> {
    let row = console_row(api, owner, id).await?;
    if row.state == StatementState::Succeeded {
        Ok(row)
    } else {
        Err(not_succeeded(&row))
    }
}

async fn page_of_row(
    api: &StatementApi,
    owner: &Owner,
    row: Statement,
    token: Option<String>,
) -> Result<Page, HttpError> {
    let id = row.id;
    // A running statement's pages are read as its rows come: a page waits a while for more, then answers what it has
    // (maybe none) with the next page at the same place; the last has no next page once the statement ends.
    if !matches!(
        row.state,
        StatementState::Running | StatementState::Succeeded
    ) {
        return Err(not_succeeded(&row));
    }
    let (_, target) = place(api, owner, &row, row.member_id).await?;
    let target = target.ok_or_else(expired)?;
    // Before the engine is asked: a result being read is the most recent, so a new statement releases others first.
    statements::reading(&api.store, owner, id, api.clock.now())
        .await
        .map_err(store_internal)?;
    // The result's types: the first page reads them from the result's schema, later pages from the row.
    let known = token
        .as_ref()
        .and(row.result_types.as_ref())
        .and_then(ResultTypes::from_value);
    let read = tokio::time::timeout(
        PAGE_CALL,
        api.engine
            .page(&target, token.as_deref(), known.as_ref(), CONSOLE_PAGE),
    )
    .await;
    let unavailable = || {
        HttpError(ApiError::new(
            ErrorCode::Unavailable,
            "The compute did not answer. Try again.",
        ))
    };
    let page = match read {
        Ok(Ok(PageRead::Page(page))) => page,
        Ok(Ok(PageRead::RowTooLarge { bytes })) => {
            statements::row_too_large(&api.store, owner, id, api.clock.now())
                .await
                .map_err(store_internal)?;
            return Err(HttpError(
                ApiError::unprocessable(format!(
                    "A row of the result is {bytes} bytes, over the console's {} bytes: read it through a \
                     notebook or a client of the compute.",
                    CONSOLE_PAGE.row_bytes
                ))
                .with_class(ROW_TOO_LARGE, None),
            ));
        }
        Ok(Ok(PageRead::Gone)) => return Err(expired()),
        Ok(Ok(PageRead::PositionGone)) => {
            return Err(HttpError(
                ApiError::new(
                    ErrorCode::Conflict,
                    "The compute no longer holds this page: read forward, asking for the next page, or run the \
                     statement again.",
                )
                .with_class(PAGE_GONE, None),
            ));
        }
        Ok(Ok(PageRead::Ended(class))) => {
            // The operation failed or was cancelled while its pages were read: the row takes the engine's end, and
            // the read answers what a statement that is not `succeeded` answers. A failure's message is not this
            // answer's, so its session stays for the state route to answer it.
            let (ended, _) = follow_keeping(api, owner, row, Duration::ZERO, Message::Kept).await?;
            if matches!(
                ended.state,
                StatementState::Running | StatementState::Succeeded
            ) {
                log_unavailable(
                    id,
                    &target,
                    &Cause::new("the result's stream ended with the engine error ")
                        .plain(&class)
                        .words(" and the operation has not ended"),
                );
                return Err(unavailable());
            }
            return Err(not_succeeded(&ended));
        }
        Ok(Ok(PageRead::NotShown(what))) => {
            return Err(HttpError(
                ApiError::unprocessable(format!(
                    "The console cannot show this result: {what}. Read it through a notebook or a client of the \
                     compute."
                ))
                .with_class(TYPE_NOT_SHOWN, None),
            ));
        }
        Ok(Err(NoAnswer(cause))) => {
            log_unavailable(id, &target, &cause);
            return Err(unavailable());
        }
        Err(_) => {
            log_unavailable(id, &target, &"the page read ran past its bound".into());
            return Err(unavailable());
        }
    };
    statements::page_read(
        &api.store,
        owner,
        id,
        page.next_cursor.as_deref(),
        page.types.as_ref().and_then(ResultTypes::to_value).as_ref(),
        api.clock.now(),
    )
    .await
    .map_err(store_internal)?;
    Ok(page)
}
