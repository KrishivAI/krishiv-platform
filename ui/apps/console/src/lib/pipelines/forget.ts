// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a refused read of pipelines takes away. Loaded only when a read says so (`readOf` in `queries.ts`).
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { ApiError } from "#lib/api/client.ts";
import { nameKey } from "#lib/jobs/unlist.ts";
import { resetEach } from "#lib/queries/reset.ts";
import type { Pipeline } from "./model.ts";
import { isList, pipelinesKey, readPipeline } from "./queries.ts";

/** When what was read was last forgotten, by its key. */
const forgot = new WeakMap<QueryClient, Map<string, number>>();
const AGAIN_MS = 30_000;

/** Whether to hide what was read under `key`, or to ask for it again where it stands. `had`: the refused read had an
 *  answer before. One that had none can be asked each time what may still be read is shown, so that is then hidden only
 *  once in a while, else it would be asked for without end. */
function hides(client: QueryClient, key: readonly string[], had: boolean): boolean {
  const last = forgot.get(client) ?? new Map<string, number>();
  const at = key.join("/");
  const hide = had || !(Math.abs(Date.now() - (last.get(at) ?? -Infinity)) < AGAIN_MS);
  if (hide) forgot.set(client, last.set(at, Date.now()));
  return hide;
}

const wasRead = (q: Query) => q.state.data !== undefined;
const onItsWay = (q: Query) => q.state.fetchStatus !== "idle";

type Of = (q: Query) => boolean;

function askAgain(client: QueryClient, queryKey: readonly string[], of: Of = () => true): void {
  const read = { queryKey, predicate: (q: Query) => wasRead(q) && of(q) };
  client.removeQueries({ ...read, type: "inactive" });
  // One that could not be read now (a 503) may be refused too: it does not stay.
  const unread = (q: Query) => read.predicate(q) && q.state.isInvalidated && !onItsWay(q);
  // Each by itself: one that is not answered does not keep another's from going.
  for (const one of client.getQueryCache().findAll(read))
    void client
      .invalidateQueries({ predicate: (q) => q === one })
      .then(() => resetEach(client, { predicate: (q) => q === one && unread(q) }));
}

/** Forgets what was read of the workspace's pipelines, also by a read on its way, which may be from before. What a page
 *  still shows is asked for again. */
export function forgetAll(client: QueryClient, ws: string, had: boolean): void {
  const queryKey = pipelinesKey(ws);
  const hide = hides(client, queryKey, had);
  resetEach(client, { queryKey, predicate: (q) => (wasRead(q) ? hide : onItsWay(q)) });
  if (!hide) askAgain(client, queryKey);
}

type Listed = { pages: { items: Pipeline[] }[] };
type Named = Pick<Pipeline, "id" | "name">;

/** Tells the pipeline at the address `at` from the others. The server takes its id and its name, in any capitals, so it
 *  may have been read by more than one address, and be known only from a list or from a read by another one. */
function oneAt(client: QueryClient, ws: string, at: string): { is: (p: Named) => boolean; reads: Of } {
  const kept = client.getQueryCache().findAll({ queryKey: pipelinesKey(ws) });
  // What was read at an address itself, and not a part of it.
  const own = new Map(
    kept.flatMap((q) => {
      const read = q.state.data as Named | undefined;
      return q.queryKey.length === 4 && read ? [[String(q.queryKey[3]), read]] : [];
    }),
  );
  const listed = kept.flatMap((q) =>
    isList(q.queryKey) ? ((q.state.data as Listed | undefined)?.pages.flatMap((p) => p.items) ?? []) : [],
  );
  const all: Named[] = [...own.values(), ...listed];
  const name = nameKey(at);
  const ids = new Set([at, ...all.filter((p) => nameKey(p.name) === name).map((p) => p.id)]);
  for (const [address, p] of own) if (nameKey(address) === name) ids.add(p.id);
  const names = new Set(all.filter((p) => ids.has(p.id)).map((p) => nameKey(p.name)));
  return {
    is: (p) => ids.has(p.id) || nameKey(p.name) === name,
    reads: (q) => {
      if (isList(q.queryKey)) return false;
      const address = String(q.queryKey[3]);
      const there = own.get(address);
      if (ids.has(address) || nameKey(address) === name || (there && ids.has(there.id))) return true;
      // A name it has or had can be another one's by now.
      return !there && names.has(nameKey(address));
    },
  };
}

/** Hides what was read of one pipeline, by any of its addresses, until an answer says that it may be read. */
function hideOne(client: QueryClient, ws: string, id: string, had: boolean, reads: Of): boolean {
  const hide = hides(client, [...pipelinesKey(ws), id], had);
  const queryKey = pipelinesKey(ws);
  if (hide) resetEach(client, { queryKey, predicate: (q) => reads(q) && (wasRead(q) || onItsWay(q)) });
  else askAgain(client, queryKey, reads);
  return hide;
}

/** Forgets one pipeline that is gone, and takes it out of the lists. What was read of the others stays: a form on one of
 *  them may hold unsaved text. */
export async function forgetOne(client: QueryClient, ws: string, id: string, had: boolean): Promise<void> {
  const { is, reads } = oneAt(client, ws, id);
  const hide = hideOne(client, ws, id, had, reads);

  const queryKey = pipelinesKey(ws);
  // One on its way for the first time may be from before, and has nothing yet to take it out of.
  if (hide) resetEach(client, { queryKey, predicate: (q) => isList(q.queryKey) && !wasRead(q) && onItsWay(q) });
  const due = new Set(
    client.getQueryCache().findAll({
      queryKey,
      predicate: (q) => {
        if (!isList(q.queryKey)) return false;
        const pages = (q.state.data as Listed | undefined)?.pages;
        return !!pages && ((hide && onItsWay(q)) || pages.some((p) => p.items.some(is)));
      },
    }),
  );
  const lists = { predicate: (q: Query) => due.has(q) };
  await client.cancelQueries(lists);
  client.setQueriesData<Listed>(
    lists,
    (now) => now && { ...now, pages: now.pages.map((p) => ({ ...p, items: p.items.filter((x) => !is(x)) })) },
  );
  void client.invalidateQueries(lists);
}

/** After a `404` to a read of something of pipeline `id`: a run or a version that is not there, a part that a deleted
 *  pipeline has no more, or the pipeline is gone. Only the pipeline's own read tells. When that fails in another way,
 *  nothing says that it is gone: it stays in the lists, and what was read of it is hidden until an answer is there. */
export async function forgetPart(
  client: QueryClient,
  ws: string,
  id: string,
  queryKey: readonly unknown[],
  had: boolean,
): Promise<void> {
  if (had) resetEach(client, { queryKey, exact: true });
  try {
    await readPipeline(ws, id);
  } catch (error) {
    const status = error instanceof ApiError ? error.status : undefined;
    if (status === 403) forgetAll(client, ws, had);
    else if (status === 404) await forgetOne(client, ws, id, had);
    else hideOne(client, ws, id, had, oneAt(client, ws, id).reads);
  }
}
