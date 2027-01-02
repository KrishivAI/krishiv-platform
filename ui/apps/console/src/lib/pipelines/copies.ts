// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A person's own copy of a pipeline, to test a change: making it, how it differs from the live one, and when it ends.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import * as m from "#lib/i18n/gen/pipelines-copy.ts";
import { timeZone } from "#lib/i18n/runtime.svelte.ts";
import type { Operation } from "#lib/sample.ts";
import type { Pipeline } from "./model.ts";
import { pipelinesKey, readOf } from "./queries.ts";
import { going, type PipelineRun } from "./runs.ts";

type Schemas = components["schemas"];
export type Copy = Schemas["PipelineCopy"];
export type TableDiff = Schemas["DatasetDiff"];
type ColumnDiff = Schemas["ColumnDiff"];
type Graph = Schemas["PipelineGraph"];

const DAY_MS = 86_400_000;

/** How a copy differs from its pipeline. */
export const diffQuery = (ws: string, copy: string) => ({
  queryKey: [...pipelinesKey(ws), copy, "diff"] as const,
  queryFn: readOf<Schemas["PipelineDiff"]>(ws, async () =>
    body(await api.GET("/api/v1/w/{ws}/pipelines/{pipeline}/diff", { params: { path: { ws, pipeline: copy } } })),
  ),
});

export type Build = "changed" | "chosen" | "all";

/** What to send for the choices of the window. */
export function copyBody(
  build: Build,
  chosen: readonly string[],
  percent: number | undefined,
): Schemas["CopyPipeline"] {
  return {
    isolate: "per-user",
    ...(build === "all" ? { full: true } : {}),
    ...(build === "chosen" ? { select: [...chosen] } : {}),
    ...(percent === undefined ? {} : { sample: percent }),
  };
}

/** The caller's copy: its id, and the operation that still builds it. The server answers the copy itself when there is
 *  one already that stands as it is. */
export async function copyPipeline(
  ws: string,
  pipeline: string,
  ask: Schemas["CopyPipeline"],
  headers: { "Idempotency-Key": string },
): Promise<{ copy: string; building: string | undefined }> {
  const made: Operation | Pipeline = body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:copy", {
      params: { path: { ws, pipeline }, header: headers },
      body: ask,
    }),
  );
  if (!("target" in made)) return { copy: made.id, building: undefined };
  return { copy: made.target.id, building: made.state === "succeeded" ? undefined : made.id };
}

export const extendCopy = async (ws: string, copy: string, headers: { "Idempotency-Key": string }): Promise<Pipeline> =>
  body(
    await api.POST("/api/v1/w/{ws}/pipelines/{pipeline}:extend", {
      params: { path: { ws, pipeline: copy }, header: headers },
    }),
  );

/** What a copy's page shows: `fresh` has the files of the live pipeline and nothing built, `broken` was never built. */
export type Stage = "making" | "broken" | "fresh" | "built";

export function stageOf(
  deployed: boolean,
  runs: readonly PipelineRun[],
  /** What builds it, when its page was opened right after it was asked for. */
  building: Pick<Operation, "state"> | undefined,
): Stage {
  if (building?.state === "pending" || building?.state === "running") return "making";
  if (!deployed) return building?.state === "failed" || building?.state === "cancelled" ? "broken" : "fresh";
  if (runs.some((r) => r.state === "completed")) return "built";
  if (going(runs[0])) return "making";
  return runs[0]?.state === "failed" ? "broken" : "built";
}

/** "29 November", with the year when it is another one than now. Empty for a time that cannot be read. */
export function onDay(iso: string | undefined | null, now: number, locale?: string): string {
  const t = Date.parse(iso ?? "");
  if (!Number.isFinite(t)) return "";
  const year = (at: number) => new Intl.DateTimeFormat("en", { timeZone: timeZone(), year: "numeric" }).format(at);
  return new Intl.DateTimeFormat(locale, {
    timeZone: timeZone(),
    day: "numeric",
    month: "long",
    ...(year(t) === year(now) ? {} : { year: "numeric" }),
  }).format(t);
}

/** "orders_daily, Asha Rao"; the copy's own name when its pipeline or its owner's name cannot be read. */
export const copyTitle = (copy: Pipeline, pipeline: string | undefined): string =>
  pipeline !== undefined && copy.owner.name ? m.title({ pipeline, person: copy.owner.name }) : copy.name;

/** It ends on its ninetieth day, and the server keeps it no longer. */
export const atLimit = (p: Pick<Pipeline, "created_at">, copy: Pick<Copy, "expires_at">): boolean =>
  Date.parse(copy.expires_at) >= Date.parse(p.created_at) + 90 * DAY_MS - 60_000;

/** It was deleted because nobody updated it, and not by a person or after it was kept longer. */
export const endedUnused = (p: Pick<Pipeline, "deleted_at">, copy: Copy): boolean =>
  Date.parse(p.deleted_at ?? "") >= Date.parse(copy.expires_at) &&
  Date.parse(copy.expires_at) <= Date.parse(copy.last_update_at) + 14 * DAY_MS + 60_000;

/** Until when a deleted copy can be brought back; `undefined` when that is over. */
export function backUntil(deletedAt: string, now: number): string | undefined {
  const until = Date.parse(deletedAt) + 7 * DAY_MS;
  return until > now ? new Date(until).toISOString() : undefined;
}

/** "10%". */
export const percentText = (percent: number, locale?: string): string =>
  new Intl.NumberFormat(locale, { style: "percent", maximumFractionDigits: 2 }).format(percent / 100);

/** A dataset with a table of its own. */
export const isTable = (d: Graph["datasets"][number]): boolean =>
  d.kind === "materialized_view" || d.kind === "streaming_table";

/** The schemas the copy writes to, as its own graph names its tables. */
export function schemasOf(graph: Graph): string[] {
  const names = graph.datasets
    .filter(isTable)
    .flatMap((d) => (d.name.includes(".") ? [d.name.slice(0, d.name.lastIndexOf("."))] : []));
  return [...new Set(names)].sort();
}

/** The other table that differs and that this one reads, by its live name. */
export function readsChanged(d: TableDiff, all: readonly TableDiff[], graph: Graph | undefined): string | undefined {
  const reads = new Set(graph?.datasets.find((x) => x.name === d.copy)?.reads.map((r) => r.name));
  return all.find((other) => other !== d && other.copy !== undefined && reads.has(other.copy))?.name;
}

function changeText(d: TableDiff, reads: string | undefined): string {
  switch (d.change) {
    case "added":
      return m.added();
    case "removed":
      return m.removed();
    case "definition_changed":
      return m.queryChanged();
    case "key_changed":
      return m.keyChanged();
    case "options_changed":
      return m.optionsChanged();
    case "format_changed":
      return m.formatChanged();
    case "unchanged":
      return reads === undefined ? m.sameQuery() : m.sameQueryReads({ name: reads });
    default:
      return m.otherChanged();
  }
}

/** Under a table's name: "Query changed, 3 columns differ". */
export function diffLine(d: TableDiff, reads?: string): string {
  const change = changeText(d, reads);
  return d.columns.length === 0 ? change : m.withColumns({ change, count: d.columns.length });
}

/** At the end of its row: "5 rows fewer". Nothing when one of the two counts is not known. */
export function rowsText(d: TableDiff): string | undefined {
  const { copy, production } = d.rows ?? {};
  if (copy === undefined || production === undefined) return undefined;
  if (copy === production) return m.rowsSame();
  return copy < production ? m.rowsFewer({ count: production - copy }) : m.rowsMore({ count: copy - production });
}

/** An Iceberg type in short: a list, a map or a struct by its kind. */
function typeText(type: unknown): string | undefined {
  if (typeof type === "string") return type || undefined;
  if (typeof type === "object" && type !== null && "type" in type) return typeText(type.type);
  return undefined;
}

export const columnLine = (c: ColumnDiff): string =>
  c.change === "added"
    ? m.columnAdded()
    : c.change === "removed"
      ? m.columnRemoved()
      : c.change === "type_changed"
        ? m.columnType()
        : m.columnOther();

/** "double, was decimal(10, 2)". */
export function columnTypes(c: ColumnDiff): string | undefined {
  const now = typeText(c.copy_type);
  const before = typeText(c.production_type);
  if (now !== undefined && before !== undefined) return m.typeNow({ now, before });
  return before === undefined ? now : m.typeWas({ before });
}
