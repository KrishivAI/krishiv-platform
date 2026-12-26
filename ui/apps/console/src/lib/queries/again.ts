// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Run again on the Queries pages. In a file of its own, loaded on the click: it needs the SQL editor's files and
// drafts, which the list itself does not (U5).
import { api, body } from "#lib/api/client.ts";
import * as m from "#lib/i18n/gen/queries.ts";
import { addToDraft } from "#lib/sql/drafts.ts";
import { writeFile } from "#lib/sql/files.ts";
import { createFree, FilesNotServed, untitledName } from "#lib/sql/saved.ts";
import { DRAFT } from "#lib/sql/tabs.ts";
import type { QuerySummary } from "./model.ts";

export { encodePath } from "#lib/sql/saved.ts";

/**
 * A query's text opened again in the SQL editor, never run from here: the record holds the text the system tables
 * keep, with its values masked, so the person reads it (a first line says so) and runs it there. It becomes a new
 * file of My files ("Untitled n.sql"), so an unsaved new query in the editor is left as it is. Answers the path.
 * A server without files gets it under the new query's own text instead.
 */
export async function openAgain(ws: string, q: Pick<QuerySummary, "id">): Promise<string> {
  const record = body(await api.GET("/api/v1/w/{ws}/queries/{query_id}", { params: { path: { ws, query_id: q.id } } }));
  if (!record.statement_text) throw new Error(m.runAgainNoText());
  const text = `-- ${m.againMasked()}\n${record.statement_text}\n`;
  try {
    const written = await createFree({ write: (path, t, token) => writeFile(ws, path, t, token) }, untitledName, text);
    return written.path;
  } catch (e) {
    if (!(e instanceof FilesNotServed)) throw e;
    addToDraft(ws, text);
    return DRAFT;
  }
}
