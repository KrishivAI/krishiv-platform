// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The row actions of the Queries pages, Cancel and Run again. In a file of its own, loaded on the click: the list
// itself needs neither, and Run again brings the SQL editor's drafts along (U5).
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/queries.ts";
import { sameSession } from "#lib/person.ts";
import { addToDraft, draftAsked } from "#lib/sql/drafts.ts";
import type { QuerySummary } from "./model.ts";

/**
 * A query's text put into the workspace's new query, never run from here: the record holds the text the system tables
 * keep, with its values masked, so the person reads it (a first line says so) and runs it there. What they typed in
 * the new query before stays above it.
 */
export async function openAgain(ws: string, q: Pick<QuerySummary, "id">, move: () => Promise<void>): Promise<void> {
  const mine = sameSession();
  const record = body(await api.GET("/api/v1/w/{ws}/queries/{query_id}", { params: { path: { ws, query_id: q.id } } }));
  await mine();
  await openText(ws, record.statement_text, move);
}

/** The same with a record's text that was read already. `move` goes to the SQL page. */
export async function openText(
  ws: string,
  masked: string | null | undefined,
  move: () => Promise<void>,
): Promise<void> {
  if (!masked) throw new Error(m.runAgainNoText());
  draftAsked.add(ws);
  addToDraft(ws, `-- ${m.againMasked()}\n${masked}\n`);
  try {
    await move();
  } finally {
    // The page took it when it opened. After a move that did not happen, the next visit shows the last tab as ever.
    draftAsked.delete(ws);
  }
}

/**
 * Cancels a live query by the statement that runs it. Answers whether it stopped: false when the statement had
 * already ended (the route answers an ended statement as it is).
 */
export async function cancelQuery(ws: string, statement: string): Promise<boolean> {
  const s = body(
    await api.POST("/api/v1/w/{ws}/statements/{statement}:cancel", { params: { path: { ws, statement } } }),
  );
  return s.state !== "succeeded" && s.state !== "failed";
}
