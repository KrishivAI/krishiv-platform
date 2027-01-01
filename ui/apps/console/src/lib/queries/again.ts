// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a query's own page and details do with it, Cancel and Run again. In a file of its own, loaded on the click:
// Run again brings the SQL editor's drafts along (U5).
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/queries.ts";
import { sameSession } from "#lib/person.ts";
import { addToDraft, draftAsked } from "#lib/sql/drafts.ts";

/**
 * A query's recorded text opened again in the SQL editor, never run from here: the system tables keep it with its values
 * masked, so the person reads it (a first line says so) and runs it there. It goes into the workspace's new query; what
 * they typed there before stays above it. `move` goes to the SQL page. `mine` stops it once the session is another one.
 */
export async function openMasked(
  ws: string,
  masked: string | null | undefined,
  move: () => Promise<void>,
  mine = sameSession(),
): Promise<void> {
  if (!masked) throw new Error(m.runAgainNoText());
  await openText(ws, `-- ${m.againMasked()}\n${masked}\n`, move, mine);
}

/** Puts a text into the workspace's new query and goes there with `move`. */
export async function openText(
  ws: string,
  text: string,
  move: () => Promise<void>,
  mine = sameSession(),
): Promise<void> {
  await mine();
  draftAsked.add(ws);
  addToDraft(ws, text);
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
