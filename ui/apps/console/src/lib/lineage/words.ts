// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The words for lineage's open values. One this release does not know is shown as the server sent it.
import * as m from "#lib/i18n/gen/lineage.ts";
import { type LineageNode, nameOf } from "./lineage.ts";

const KINDS: Record<string, () => string> = {
  table: m.kindTable,
  view: m.kindView,
  metric_view: m.kindMetricView,
  materialized_view: m.kindMaterializedView,
  streaming_table: m.kindStreamingTable,
  volume: m.kindVolume,
};
const FROM: Record<string, () => string> = {
  engine: m.sourceEngine,
  pipeline: m.sourcePipeline,
  ingest: m.sourceIngest,
  view: m.sourceView,
  sync: m.sourceSync,
};
const ACCESS: Record<string, () => string> = { read: m.accessRead, write: m.accessWrite };
/** What the used-by answer names as not looked at. */
const NOT_RECORDED: Record<string, () => string> = {
  "saved queries": m.usesSavedQueries,
  dashboards: m.usesDashboards,
  jobs: m.usesJobs,
  "single queries": m.usesSingleQueries,
  "Python tasks": m.usesPythonTasks,
  "outside clients": m.usesOutsideClients,
};

export const kindText = (kind: string): string => KINDS[kind]?.() ?? kind;
export const sourceText = (source: string): string => FROM[source]?.() ?? source;
export const accessText = (access: string): string => ACCESS[access]?.() ?? access;
export const notRecordedText = (what: string): string => NOT_RECORDED[what]?.() ?? what;

export const branchText = (branch: string): string => m.branch({ name: branch.slice(0, 8) });
/** A node's name where it is read alone. A branch has the name of its main line, so it says which one it is. */
export const labelOf = (n: Pick<LineageNode, "id" | "name" | "branch_id">): string =>
  n.branch_id ? `${nameOf(n)} (${branchText(n.branch_id)})` : nameOf(n);
