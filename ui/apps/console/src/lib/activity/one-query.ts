// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One query by the key of its row. The engine's id alone may repeat on another compute or in another session, and the
// server reads one query by that id only: an answer that is another query is not taken, and the row's own is then
// looked for in the list.
import { api, ApiError, body } from "#lib/api/client.ts";
import { publicId } from "#lib/api/public-id.ts";
import { readRecord, type QueryRecord } from "#lib/queries/record.ts";

/** The compute, session and engine's id of a key (`cmp/s/q`, a `/` inside a part is `%2F`); an id alone is no key. */
export function keyParts(key: string): { compute: string; session: string; id: string } | undefined {
  const parts = key.split("/").map((p) => p.replaceAll("%2F", "/").replaceAll("%25", "%"));
  const [compute, session, id] = parts;
  return parts.length === 3 && compute && session !== undefined && id ? { compute, session, id } : undefined;
}

/** `byId`: the server answers this very query to its id alone, so its own page shows it too. */
export type OneQuery = { record: QueryRecord; byId: boolean };

const PAGE_SIZE = 200;
/** The most pages read for one query; the list has what runs first, then the newest that ended. */
const PAGES = 10;

/** `known` is the row's record as a list read it: one that ended does not change any more. */
export async function readOne(ws: string, key: string, known?: QueryRecord): Promise<OneQuery> {
  const parts = keyParts(key);
  if (!parts) return { record: await readRecord(ws, key), byId: true };
  try {
    const record = await readRecord(ws, parts.id);
    if (record.id === key) return { record, byId: true };
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 404)) throw e;
  }
  if (known?.phase === "history") return { record: known, byId: false };
  let token: string | undefined;
  for (let page = 0; page < PAGES; page++) {
    const read = body(
      await api.GET("/api/v1/w/{ws}/queries", {
        params: {
          path: { ws },
          query: {
            compute: publicId("cmp", parts.compute),
            page_size: PAGE_SIZE,
            ...(token ? { page_token: token } : {}),
          },
        },
      }),
    );
    const record = read.items.find((r) => r.id === key);
    if (record) return { record, byId: false };
    token = read.next_page_token ?? undefined;
    if (!token) break;
  }
  throw new ApiError(404, undefined);
}
