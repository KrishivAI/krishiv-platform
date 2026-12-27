// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What "+ New" offers. Loaded when the menu or the palette is first opened, so no page carries it; the frame itself
// only asks whether there is anything to make (`newKinds` in `menu.ts`).
import type { QueryClient } from "@tanstack/svelte-query";
import { addressName, addressParts } from "#lib/catalog/address.ts";
import { catalogKeys } from "#lib/catalog/keys.ts";
import * as m from "#lib/i18n/gen/frame.ts";
// The names only this menu says; the others are also a button on their page.
import * as n from "#lib/i18n/gen/new.ts";

/** The groups of "+ New", in order. */
export const NEW_GROUPS = ["explore", "data", "run"] as const;
export type NewGroup = (typeof NEW_GROUPS)[number];

/**
 * What the page a person is on hands to the page "+ New" opens: `from`, a table to start from, or `into`, the schema
 * the new object goes to. Both are dotted names, as `addressName` writes them, in the address (`?from=`, `?into=`).
 */
export type Origin = { from?: string; into?: string };

/** What is read of a page's address: the router's own is read-only. */
type Address = { pathname: string; searchParams: Pick<URLSearchParams, "get"> };

/** The kinds a query can start from with `SELECT *`. */
const READ_AS_ROWS: readonly string[] = ["table", "view"];

/**
 * The origin a page of the catalog gives. What an address of three parts names (a table, a volume, a function) is in
 * the answer the page itself reads; until that is here, only the schema is known.
 */
export function originOf(client: Pick<QueryClient, "getQueryData">, ws: string, url: Address): Origin {
  const parts = addressParts(url.pathname);
  const name = addressName(parts);
  const into = name !== undefined && parts.length > 1 ? addressName(parts.slice(0, 2)) : undefined;
  if (name === undefined || into === undefined) return {};
  if (parts.length < 3) return { into };
  const key = catalogKeys.lookup(ws, name, url.searchParams.get("kind") ?? undefined);
  const kind = client.getQueryData<{ items: { kind: string }[] }>(key)?.items[0]?.kind;
  return kind !== undefined && READ_AS_ROWS.includes(kind) ? { from: name, into } : { into };
}

/** "+ New": each entry only with the right to create it; `create` is the capability report's kind. */
export type NewEntry = { create: string; path: string; group: NewGroup; takes?: keyof Origin };
export const NEW_MENU: readonly NewEntry[] = [
  { create: "query", path: "/sql", group: "explore", takes: "from" },
  { create: "notebook", path: "/files?new=notebook", group: "explore", takes: "from" },
  { create: "dashboard", path: "/dashboards?new=dashboard", group: "explore", takes: "from" },
  { create: "file", path: "/files?new=file", group: "explore" },
  { create: "ingest", path: "/ingest/new", group: "data", takes: "into" },
  { create: "table", path: "/catalog/__new-table", group: "data", takes: "into" },
  { create: "catalog", path: "/catalog?new=catalog", group: "data" },
  { create: "connection", path: "/catalog/__connect", group: "data" },
  { create: "job", path: "/jobs/new", group: "run", takes: "from" },
  { create: "pipeline", path: "/pipelines?new=pipeline", group: "run", takes: "from" },
  { create: "alert", path: "/alerts/new", group: "run", takes: "from" },
  { create: "compute", path: "/computes/new", group: "run" },
];

/** The "+ New" kinds whose page reads its `takes` parameter. Add a kind here with the page that reads it. */
export const FILLED_IN: ReadonlySet<string> = new Set(["query", "table"]);

/** What an entry takes from the page a person is on, or nothing when its page would not read it. */
export function takenBy(e: NewEntry, origin: Origin): string | undefined {
  return e.takes && FILLED_IN.has(e.create) ? origin[e.takes] : undefined;
}

/** The address an entry opens, with what it takes from the page a person is on. */
export function newPath(e: NewEntry, origin: Origin): string {
  const name = takenBy(e, origin);
  if (!e.takes || name === undefined) return e.path;
  return `${e.path}${e.path.includes("?") ? "&" : "?"}${e.takes}=${encodeURIComponent(name)}`;
}

/** The entries of these kinds, in menu order; a kind this console does not know is skipped. */
export function newEntries(kinds: readonly string[]): NewEntry[] {
  return NEW_MENU.filter((e) => kinds.includes(e.create));
}

const NEW: Record<string, () => string> = {
  query: m.newQuery,
  notebook: n.newNotebook,
  dashboard: m.newDashboard,
  file: n.newFile,
  job: m.newJob,
  pipeline: n.newPipeline,
  alert: m.newAlert,
  compute: m.newCompute,
  table: n.newTable,
  ingest: n.newIngest,
  catalog: n.newCatalog,
  connection: n.newConnection,
};
export const newLabel = (kind: string): string => NEW[kind]?.() ?? kind;
