// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the palette offers beyond its commands, in a workspace: the person's own latest queries, the catalog's names
// that hold what is typed (the server's search), and what this tab has already read (the lists of dashboards, alerts
// and computes, an external database's tables), which that search does not cover.
// `Palette.svelte` loads it when the palette opens.
import { type QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { api, body } from "#lib/api/client.ts";
import { readAlert } from "#lib/alerts/document.ts";
import { catalogKeys } from "#lib/catalog/keys.ts";
import { addressOf } from "#lib/catalog/address.ts";
import { type Found, type Item, kindWord } from "#lib/catalog/namesearch.ts";
import { nameParts } from "#lib/catalog/objects.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { frameKeys } from "#lib/frame-query.ts";
import { paletteCommands } from "#lib/i18n/gen/frame.ts";
import * as m from "#lib/i18n/gen/palette.ts";
export { REST_MS, watchFound } from "#lib/catalog/namesearch.ts";
export { consolePath } from "#lib/nav.ts";
import { firstLine, type QueryRecord } from "#lib/queries/model.ts";
import { type Command, workspaceBase } from "./menu.ts";

export type Group = "recent" | "pages" | "objects" | "commands";
/** A row of the palette; `kind` is what the thing is, said beside its name. */
export type Entry = Command & { group: Group; kind?: string };
export type { Found, Item };

export const placeholder = m.palettePlaceholder;
export const groupLabel: Readonly<Record<Group, () => string>> = {
  recent: m.paletteRecent,
  pages: m.palettePages,
  objects: m.paletteObjects,
  commands: paletteCommands,
};

export const RECENT_SHOWN = 5;
export const OBJECTS_SHOWN = 20;
/** Read past the ones shown, as the same text run again is one entry. */
const RECENT_READ = 25;

/** The person's own latest queries. `me` is their id. */
export const recentQuery = (ws: string, me: string) => ({
  queryKey: ["w", ws, "query", "palette", me] as const,
  queryFn: async () =>
    body(
      await api.GET("/api/v1/w/{ws}/queries", {
        params: { path: { ws }, query: { person: me, page_size: RECENT_READ } },
      }),
    ).items,
});

/** Tells `set` the person's latest queries, now and at each change, until the returned function is called. */
export function watchRecent(client: QueryClient, ws: string, me: string, set: (rows: QueryRecord[]) => void) {
  const observer = new QueryObserver(client, recentQuery(ws, me));
  const stop = observer.subscribe((result) => set(result.data ?? []));
  set(observer.getCurrentResult().data ?? []);
  return stop;
}

/** The latest queries as entries: newest first, a text once, none without a text. */
export function recentItems(ws: string, records: readonly QueryRecord[]): Item[] {
  const at = (r: QueryRecord) => Date.parse(r.submitted_at ?? "") || 0;
  const seen = new Set<string>();
  const items: Item[] = [];
  for (const r of [...records].sort((a, b) => at(b) - at(a))) {
    const text = (r.statement_text ?? "").trim();
    if (!text || seen.has(text)) continue;
    seen.add(text);
    items.push({
      id: `query:${r.id}`,
      label: firstLine(text),
      kind: m.paletteKindQuery(),
      path: `${workspaceBase(ws)}/queries/${encodeURIComponent(r.query_id)}`,
    });
    if (items.length === RECENT_SHOWN) break;
  }
  return items;
}

type CatalogItem = components["schemas"]["CatalogItem"];
type SchemaItem = components["schemas"]["SchemaItem"];
type ObjectItem = components["schemas"]["ObjectItem"];
type DashboardItem = components["schemas"]["ObjectSummary"];
type AlertItem = components["schemas"]["AlertObject"];
type ComputeItem = components["schemas"]["Compute"];

/** The part of the query client this reads. */
export type Cache = {
  getQueriesData: (filter: { queryKey: readonly unknown[] }) => [readonly unknown[], unknown][];
};

/** The rows of a cached list, one page or many; none for data of another shape. */
function rowsOf<T>(data: unknown): T[] {
  const d = data as { pages?: { items?: T[] }[]; items?: T[] } | null | undefined;
  if (Array.isArray(d?.pages)) return d.pages.flatMap((p) => p.items ?? []);
  return Array.isArray(d?.items) ? d.items : [];
}

/** Every object with a page that this tab's cache holds for the workspace, each once. Asks the server nothing. */
export function loadedItems(cache: Cache, ws: string): Item[] {
  const found = new Map<string, Item>();
  const add = (item: Item) => void (found.has(item.id) || found.set(item.id, item));
  const lists = <T>(queryKey: readonly unknown[]) =>
    cache.getQueriesData({ queryKey }).map(([key, data]) => ({ key, rows: rowsOf<T>(data) }));
  const base = workspaceBase(ws);

  const catalogs = new Map(
    lists<CatalogItem>(catalogKeys.catalogs(ws)).flatMap(({ rows }) => rows.map((c) => [c.id, c] as const)),
  );
  for (const c of catalogs.values())
    add({
      id: `catalog:${c.id}`,
      label: c.name,
      kind: c.kind === "foreign" ? m.paletteKindDatabase() : m.paletteKindCatalog(),
      path: c.kind === "foreign" ? addressOf(ws, "__database", c.name) : addressOf(ws, c.name),
    });
  for (const { rows } of lists<SchemaItem>(["w", ws, "schema", "list"]))
    for (const s of rows) {
      const parent = catalogs.get(s.catalog_id);
      if (!parent) continue; // Its address needs the catalog's name.
      add({
        id: `schema:${s.id}`,
        label: `${parent.name}.${s.name}`,
        kind: m.paletteKindSchema(),
        path: addressOf(ws, parent.name, s.name),
      });
    }
  for (const { rows } of lists<ObjectItem>(["w", ws, "object", "list"]))
    for (const o of rows)
      add({
        id: `object:${o.id}`,
        label: o.full_name,
        kind: kindWord(o.kind),
        path: addressOf(ws, ...nameParts(o.full_name)),
      });
  // A foreign database's lists: `[…, catalog]` holds its schemas, `[…, catalog, schema]` that schema's tables.
  const foreign = ["w", ws, "catalog", "foreign"];
  for (const { key, rows } of lists<{ name: string }>(foreign)) {
    const [cat, sch] = key.slice(foreign.length) as string[];
    const parent = catalogs.get(cat ?? "");
    if (!parent) continue;
    const under = sch === undefined ? [parent.name] : [parent.name, sch];
    for (const r of rows) {
      const parts = [...under, r.name];
      add({
        id: `foreign:${JSON.stringify([cat, ...parts.slice(1)])}`,
        label: parts.join("."),
        kind: sch === undefined ? m.paletteKindSchema() : m.paletteKindTable(),
        path: addressOf(ws, "__database", ...parts),
      });
    }
  }
  for (const { rows } of lists<DashboardItem>(["w", ws, "dashboard", "list"]))
    for (const d of rows)
      add({
        id: `dashboard:${d.id}`,
        label: d.title || d.name,
        kind: m.paletteKindDashboard(),
        path: `${base}/dashboards/${encodeURIComponent(d.id)}`,
      });
  for (const { rows } of lists<AlertItem>(["w", ws, "alert", "list"]))
    for (const a of rows)
      add({
        id: `alert:${a.id}`,
        label: readAlert(a.document).title || a.name,
        kind: m.paletteKindAlert(),
        path: `${base}/alerts/${encodeURIComponent(a.id)}`,
      });
  for (const key of [frameKeys.computes(ws), frameKeys.usableComputes(ws)])
    for (const { rows } of lists<ComputeItem>(key))
      for (const c of rows)
        add({
          id: `compute:${c.id}`,
          label: c.name,
          kind: m.paletteKindCompute(),
          path: `${base}/computes/${encodeURIComponent(c.name)}`,
        });
  return [...found.values()];
}

/** How well a name answers what was typed: its last part starts with it, the whole name does, or it is inside. */
function rank(label: string, needle: string): number {
  const l = label.toLowerCase();
  if (l.slice(l.lastIndexOf(".") + 1).startsWith(needle)) return 0;
  return l.startsWith(needle) ? 1 : 2;
}

type From = {
  commands: readonly Command[];
  recent: readonly Item[];
  /** What this tab has read. */
  objects: readonly Item[];
  /** What the server's search last said, for this text or an earlier one. */
  found?: Found | undefined;
};

/**
 * The objects for what is typed, each once and the closest names first. The server matches the parts of a dotted
 * name one by one, so its answer to this very text stands as it is; an earlier answer is narrowed until the next one.
 */
function objectsFor(typed: string, { objects, found }: From): Item[] {
  const text = typed.trim();
  const needle = text.toLowerCase();
  if (!needle) return [];
  const holds = (i: Item) => i.label.toLowerCase().includes(needle);
  const byId = new Map<string, Item>();
  if (found) for (const i of found.items) if (found.q === text || holds(i)) byId.set(i.id, i);
  // A row this tab has read knows more: an external database has its own address.
  for (const i of objects) if (holds(i) || byId.has(i.id)) byId.set(i.id, i);
  return [...byId.values()].sort(
    (a, b) => rank(a.label, needle) - rank(b.label, needle) || a.label.localeCompare(b.label),
  );
}

/** The line under the rows, when there is something to say of the search: it runs, it failed, or more names match. */
export function noteFor(typed: string, from: From): string | undefined {
  const text = typed.trim();
  if (!text) return undefined;
  const { found } = from;
  if (found && (found.q !== text || found.state === "asking")) return m.paletteSearching();
  if (found?.state === "failed") return m.paletteSearchFailed();
  return found?.more || objectsFor(typed, from).length > OBJECTS_SHOWN ? m.paletteMore() : undefined;
}

/**
 * The palette's rows for what is typed, group by group: recent, pages, objects, commands. Objects show only once
 * something is typed, the closest names first and at most `OBJECTS_SHOWN`.
 */
export function entriesFor(typed: string, from: From, openItem: (path: string) => void): Entry[] {
  const needle = typed.trim().toLowerCase();
  const matches = <T extends { label: string }>(all: readonly T[]) =>
    all.filter((e) => e.label.toLowerCase().includes(needle));
  const entry = (group: Group) => (i: Item) => ({
    id: i.id,
    label: i.label,
    kind: i.kind,
    group,
    run: () => openItem(i.path),
  });
  const commands = matches(from.commands);
  const isPage = (c: Command) => c.id.startsWith("go:");
  const objects = objectsFor(typed, from).slice(0, OBJECTS_SHOWN);
  return [
    ...matches(from.recent).map(entry("recent")),
    ...commands.filter(isPage).map((c) => ({ ...c, group: "pages" as const })),
    ...objects.map(entry("objects")),
    ...commands.filter((c) => !isPage(c)).map((c) => ({ ...c, group: "commands" as const })),
  ];
}
