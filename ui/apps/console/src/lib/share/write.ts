// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The writes of the Share dialog. A level is several verbs and a change of level up to three calls: what is missing is
// given first and what is too much removed last, so a call that fails in between leaves the old access or more.
import type { QueryClient } from "@tanstack/svelte-query";
import { ended } from "#lib/access/ends.ts";
import { grantsQuery } from "#lib/access/objects.ts";
import { api, body } from "#lib/api/client.ts";
import { difference, kindOf, verbsOf, type Level } from "./levels.ts";
import { first } from "./people.ts";

type Change = { object: string; grantee: string; verbs: string[]; kind?: string };

const give = async (ws: string, change: Change, expires_at: string | null) =>
  body(await api.POST("/api/v1/w/{ws}/grants", { params: { path: { ws } }, body: { ...change, expires_at } }));

/** The answer has no body; a refusal is thrown by the client. */
async function take(ws: string, change: Change): Promise<void> {
  await api.DELETE("/api/v1/w/{ws}/grants", { params: { path: { ws } }, body: change });
}

/** Gives `level` to somebody without direct access. It has no end, also where an ended grant of theirs had one. */
export const share = (ws: string, object: string, grantee: string, level: Level) =>
  give(ws, { object, grantee, verbs: [...verbsOf(kindOf(object), level)] }, null);

/**
 * Moves somebody's direct access to `level`, or takes all of it away without one. What they hold is read anew first: a
 * change made elsewhere since the dialog read it is not undone by accident. An end they have goes on to the new verbs,
 * except `MANAGE`, which takes none.
 */
export async function setLevel(
  client: QueryClient,
  ws: string,
  object: string,
  grantee: string,
  level: Level | undefined,
): Promise<void> {
  const now = Date.now();
  const { items } = await client.fetchQuery({ ...grantsQuery(ws, object, ""), staleTime: 0 });
  const rows = items.filter((g) => g.source === "direct" && g.grantee.id === grantee && !ended(g.expires_at, now));
  const verbs = rows.filter((g) => g.verb !== "CREATE");
  const held = verbs.map((g) => g.verb);
  if (level === undefined) {
    if (held.length > 0) await take(ws, { object, grantee, verbs: held });
    for (const g of rows) if (g.verb === "CREATE") await take(ws, { object, grantee, verbs: ["CREATE"], kind: g.kind });
    return;
  }
  const { grant, remove } = difference(kindOf(object), held, level);
  const until = first(verbs.map((g) => g.expires_at)) ?? null;
  const lasting = until === null ? grant : grant.filter((v) => v !== "MANAGE");
  if (lasting.length > 0) await give(ws, { object, grantee, verbs: lasting }, until);
  if (lasting.length < grant.length) await give(ws, { object, grantee, verbs: ["MANAGE"] }, null);
  if (remove.length > 0) await take(ws, { object, grantee, verbs: remove });
}
