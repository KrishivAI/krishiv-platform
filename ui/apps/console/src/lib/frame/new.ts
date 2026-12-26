// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What "+ New" offers. Loaded when the menu or the palette is first opened, so no page carries it; the frame itself
// only asks whether there is anything to make (`newKinds` in `menu.ts`).
import * as m from "#lib/i18n/gen/frame.ts";

/** The groups of "+ New", in order. */
export const NEW_GROUPS = ["explore", "data", "run"] as const;
export type NewGroup = (typeof NEW_GROUPS)[number];

/**
 * What the page a person is on hands to the page "+ New" opens: `from`, a table to start from, or `into`, the schema
 * the new object goes to. Both are dotted names, as `addressName` writes them, in the address (`?from=`, `?into=`).
 */
export type Origin = { from?: string; into?: string };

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
export const FILLED_IN: ReadonlySet<string> = new Set(["table"]);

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
  notebook: m.newNotebook,
  dashboard: m.newDashboard,
  file: m.newFile,
  job: m.newJob,
  pipeline: m.newPipeline,
  alert: m.newAlert,
  compute: m.newCompute,
  table: m.newTable,
  ingest: m.newIngest,
  catalog: m.newCatalog,
  connection: m.newConnection,
};
export const newLabel = (kind: string): string => NEW[kind]?.() ?? kind;
