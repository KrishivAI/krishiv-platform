// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words of the Share dialog and of the lists of shares: a level's name and what it allows, and a kind's name.
import { addressOf } from "#lib/catalog/address.ts";
import { nameParts } from "#lib/catalog/objects.ts";
import * as m from "#lib/i18n/gen/share.ts";
import type { Level } from "./levels.ts";

const NAMES: Record<Level, () => string> = {
  use: m.levelUse,
  view: m.levelView,
  run: m.levelRun,
  edit: m.levelEdit,
  manage: m.levelManage,
};
export const levelWord = (level: Level): string => NAMES[level]();

/** Kinds that hold others: "Can use" opens them, no more, and "Can view" reads all that lies in them. */
const HOLDERS = ["workspace", "catalog", "foreign_catalog", "schema"];

export function levelText(kind: string, level: Level): string {
  if (level === "use") return HOLDERS.includes(kind) ? m.levelUseParentBody() : m.levelUseBody();
  if (level === "view") return HOLDERS.includes(kind) ? m.levelViewParentBody() : m.levelViewBody();
  if (level === "run") return m.levelRunBody();
  return level === "edit" ? m.levelEditBody() : m.levelManageBody();
}

/** The kinds the server resolves today, in the order of the lists' filter. */
const KINDS: Record<string, () => string> = {
  table: m.kindTable,
  view: m.kindView,
  materialized_view: m.kindMaterializedView,
  metric_view: m.kindMetricView,
  streaming_table: m.kindStreamingTable,
  volume: m.kindVolume,
  function: m.kindFunction,
  schema: m.kindSchema,
  catalog: m.kindCatalog,
  foreign_catalog: m.kindForeignCatalog,
  secret: m.kindSecret,
  tag: m.kindTag,
  workspace: m.kindWorkspace,
};
export const SHARED_KINDS: readonly string[] = Object.keys(KINDS);
/** Kinds that take access requests before the lists of shares know them. */
const REQUESTED: Record<string, () => string> = {
  file: m.kindFile,
  notebook: m.kindNotebook,
  dashboard: m.kindDashboard,
  saved_query: m.kindSavedQuery,
  job: m.kindJob,
};
export const kindName = (kind: string): string => (KINDS[kind] ?? REQUESTED[kind])?.() ?? kind;

/** Kinds with no page of their own in the catalog. */
const PAGELESS = ["secret", "tag", "workspace"];
export const inCatalog = (kind: string): boolean => kind in KINDS && !PAGELESS.includes(kind);

/** The page of a catalog object by its dotted name; the kind goes along, since a table and a function may share one. */
export const pageOf = (ws: string, kind: string, name: string): string | undefined =>
  inCatalog(kind) ? `${addressOf(ws, ...nameParts(name))}?kind=${encodeURIComponent(kind)}` : undefined;
