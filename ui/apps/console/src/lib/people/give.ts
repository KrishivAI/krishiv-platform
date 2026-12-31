// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Giving data to somebody: what may be chosen, what they get for it, and the calls. The windows that invite, answer a
// request and give access share it.
import type { QueryClient } from "@tanstack/svelte-query";
import { managesQuery } from "#lib/access/manages.ts";
import { grantsQuery } from "#lib/access/objects.ts";
import { api, body } from "#lib/api/client.ts";
import { searchQuery } from "#lib/catalog/namesearch.ts";
import * as m from "#lib/i18n/gen/give.ts";
import { agentLevels, levelsOf, verbsOf, type Level } from "#lib/share/levels.ts";
import { parentsQuery, type Parent } from "#lib/share/parents.ts";
import { inCatalog } from "#lib/share/words.ts";

/** Something of the catalog; `id` is its reference, `<kind>/<id>`. */
export type Target = { id: string; kind: string; name: string };
/** What a person chose: the data, what they can do with it, and for how many days (0: no end). */
export type Gift = { target: Target; level: Level; days: number };

export const ENDS = [0, 7, 30] as const;

/** What can be given on `kind`, weakest first. Opening alone is not on offer: it comes with what lies below. */
export const giftLevels = (kind: string, agent = false): Level[] =>
  (agent ? agentLevels(kind) : levelsOf(kind)).filter((l) => l === "view" || l === "edit" || l === "manage");

const WORDS: Record<string, () => string> = {
  use: m.canUse,
  view: m.canRead,
  run: m.canRun,
  edit: m.canChange,
  manage: m.canManage,
};
export const canWord = (level: Level): string => WORDS[level]?.() ?? level;

/** The names that match, of what can be read: only that can be given here. */
export async function findData(client: QueryClient, ws: string, q: string) {
  const { items, more } = await client.fetchQuery(searchQuery(ws, q));
  const targets = items
    .filter((i) => inCatalog(i.kind) && giftLevels(i.kind).includes("view"))
    .map((i): Target => ({ id: `${i.kind}/${i.id}`, kind: i.kind, name: i.full_name }));
  return { items: targets, more };
}

/** Kinds whose data is everything in them. */
const HOLDERS = ["catalog", "foreign_catalog", "schema"];
/** Kinds that a query reads. */
const QUERIED = ["table", "streaming_table", "view", "metric_view", "materialized_view"];

/** The first line of what they get: the thing, in the verb chosen, and what it is good for. */
export function getsText({ kind, name }: Pick<Target, "kind" | "name">, level: Level): { text: string; line: string } {
  const all = HOLDERS.includes(kind);
  if (level === "view")
    return all
      ? { text: m.getReadAll({ name }), line: m.alsoLater() }
      : { text: m.getRead({ name }), line: QUERIED.includes(kind) ? m.toRead() : m.toOpen() };
  if (level === "run") return { text: m.getRun({ name }), line: m.toRun() };
  if (level === "edit") return { text: m.getChange({ name }), line: m.toChange() };
  if (level === "manage") return { text: m.getManage({ name }), line: all ? m.toManageAll() : m.toManage() };
  return { text: m.getUse({ name }), line: m.toUse() };
}

/** When access given at `now` for `days` ends. */
export const endOf = (days: number, now: number): string | null =>
  days === 0 ? null : new Date(now + days * 86_400_000).toISOString();

/** Whether access that ends at `iso` is there until `until`; without an end it always is. */
const lasts = (iso: string | null | undefined, until: string | null) =>
  iso == null || (until !== null && Date.parse(iso) >= Date.parse(until));

/** What has to be opened for `grantee` to reach the data: `open` the caller can open, `closed` it cannot, and somebody
 * else has to look at. What they can open already counts when it lasts as long as what is given: `days` days, 0 without an
 * end. Without a grantee: for a new person, who can open nothing yet. */
export type Reach = { open: Parent[]; closed: Parent[] };
export const reachQuery = (client: QueryClient, ws: string, target: Target, grantee: string | undefined, days = 0) => ({
  queryKey: ["w", ws, "grant", "~reach", target.id, grantee ?? "", days] as const,
  queryFn: async (): Promise<Reach> => {
    const until = endOf(days, Date.now());
    // Only the catalog's names are paths: a dashboard may have a dot in its name and lies in nothing.
    const parents = inCatalog(target.kind)
      ? await client.fetchQuery(parentsQuery(client, ws, target.kind, target.name))
      : [];
    const states = await Promise.all(
      parents.map(async (p) => {
        if (!(await client.fetchQuery(managesQuery(ws, p.object)))) return "closed";
        if (grantee === undefined) return "open";
        const { items } = await client.fetchQuery({ ...grantsQuery(ws, p.object, grantee), staleTime: 0 });
        return items.some((g) => ["USE", "MANAGE"].includes(g.verb) && lasts(g.expires_at, until)) ? "has" : "open";
      }),
    );
    // The outermost first, as a path is read.
    const of = (state: string) => parents.filter((_, i) => states[i] === state).reverse();
    return { open: of("open"), closed: of("closed") };
  },
});

const post = async (ws: string, object: string, grantee: string, verbs: readonly string[], expires_at: string | null) =>
  body(
    await api.POST("/api/v1/w/{ws}/grants", {
      params: { path: { ws } },
      body: { object, grantee, verbs: [...verbs], expires_at },
    }),
  );

/** Opens what holds the data, for those who cannot open it yet. */
export const openParents = async (ws: string, grantee: string, parents: readonly Parent[], until: string | null) => {
  for (const p of parents) await post(ws, p.object, grantee, ["USE"], until);
};

/**
 * Gives the data, then what is needed to reach it. A verb somebody holds already for as long or longer is left as it
 * is: giving access never shortens what is there. Managing has no end on the server.
 */
export async function giveData(
  client: QueryClient,
  ws: string,
  { target, level, days }: Gift,
  grantee: string,
  isNew = false,
): Promise<void> {
  const now = Date.now();
  const lasting = level === "manage" ? 0 : days;
  const until = endOf(lasting, now);
  const reach = await client.fetchQuery({
    ...reachQuery(client, ws, target, isNew ? undefined : grantee, lasting),
    staleTime: 0,
  });
  let verbs = verbsOf(target.kind, level);
  if (!isNew) {
    const { items } = await client.fetchQuery({ ...grantsQuery(ws, target.id, grantee), staleTime: 0 });
    const held = items.filter((g) => g.source === "direct" && g.grantee.id === grantee && lasts(g.expires_at, until));
    verbs = verbs.filter((v) => !held.some((g) => g.verb === v));
  }
  if (verbs.length > 0) await post(ws, target.id, grantee, verbs, until);
  await openParents(ws, grantee, reach.open, until);
}
