// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The row actions of the Queries pages, Cancel and Run again. In a file of its own, loaded on the click: the list
// itself needs neither, and Run again brings the SQL editor's files and drafts along (U5).
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/queries.ts";
import { sameSession } from "#lib/person.ts";
import { addToDraft, draftAsked } from "#lib/sql/drafts.ts";
import { writeFile } from "#lib/sql/files.ts";
import { createFree, FilesNotServed, untitledName } from "#lib/sql/saved.ts";
import { DRAFT } from "#lib/sql/tabs.ts";
import type { QuerySummary } from "./model.ts";
import { readRecord } from "./record.ts";

export { encodePath } from "#lib/sql/saved.ts";

/**
 * A query's text opened again in the SQL editor, never run from here: the record holds the text the system tables
 * keep, with its values masked, so the person reads it (a first line says so) and runs it there. It becomes a new
 * file of My files ("Untitled n.sql"), so an unsaved new query in the editor is left as it is. Answers the path.
 * A server without files gets it under the new query's own text instead.
 * `mine` stops it once the session is another one.
 */
export async function openAgain(
  ws: string,
  q: Pick<QuerySummary, "id" | "compute_id" | "session">,
  mine = sameSession(),
): Promise<string> {
  const record = await readRecord(ws, q.id, { compute: q.compute_id, session: q.session });
  return openMasked(ws, record.statement_text, mine);
}

/** The same with a record's text that was read already. */
export async function openMasked(ws: string, masked: string | null | undefined, mine = sameSession()): Promise<string> {
  if (!masked) throw new Error(m.runAgainNoText());
  return openText(ws, `-- ${m.againMasked()}\n${masked}\n`, mine);
}

/** Puts a text into a new file of My files for the SQL editor, or under the new query on a server without files. */
export async function openText(ws: string, text: string, mine = sameSession()): Promise<string> {
  try {
    const written = await createFree(
      { write: (path, t, token) => writeFile(ws, path, t, token) },
      untitledName,
      text,
      mine,
    );
    return written.path;
  } catch (e) {
    if (!(e instanceof FilesNotServed)) throw e;
    await mine(e);
    draftAsked.add(ws);
    addToDraft(ws, text);
    return DRAFT;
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
