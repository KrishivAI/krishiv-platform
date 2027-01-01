// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// One query by the key of its row. The engine's id alone may repeat on another compute or in another session.
import { ApiError } from "#lib/api/client.ts";
import { readRecord, type QueryRecord } from "#lib/queries/record.ts";

/** The compute, session and engine's id of a key (`cmp/s/q`, a `/` inside a part is `%2F`); an id alone is no key. */
export function keyParts(key: string): { compute: string; session: string; id: string } | undefined {
  const parts = key.split("/").map((p) => p.replaceAll("%2F", "/").replaceAll("%25", "%"));
  const [compute, session, id] = parts;
  return parts.length === 3 && compute && session !== undefined && id ? { compute, session, id } : undefined;
}

/** Another query than the one asked for is never the answer. A 404: it is gone, or may no longer be read. */
export async function readOne(ws: string, key: string): Promise<QueryRecord> {
  const parts = keyParts(key);
  if (!parts) return readRecord(ws, key);
  const record = await readRecord(ws, parts.id, parts);
  if (record.id !== key) throw new ApiError(404, undefined);
  return record;
}

let visits = 0;
/** The end of the key of a read that has the engine's id only: of this visit alone. An earlier visit's read that is
 *  still on its way answers under its own key, so it says nothing here. */
export const ownVisit = () => ["visit", ++visits] as const;
