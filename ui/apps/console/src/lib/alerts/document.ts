// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// An alert's document, read with care: the API's schema leaves it open, and a field this console does not know is kept
// for the save and not shown.
import type { components } from "#lib/api/schema.gen.ts";

export type AlertObject = components["schemas"]["AlertObject"];
export type AlertEvaluation = components["schemas"]["AlertEvaluation"];
export type Raw = Readonly<Record<string, unknown>>;

export const REDUCES = ["first", "min", "max", "sum", "avg"] as const;
export type Reduce = (typeof REDUCES)[number];
export const OPERATORS = ["gt", "gte", "lt", "lte", "eq", "ne"] as const;
export type Operator = (typeof OPERATORS)[number];
export const NO_DATA = ["no_data", "ok", "triggered"] as const;
export type OnNoData = (typeof NO_DATA)[number];

export type Condition =
  { type: "any_rows" } | { type: "threshold"; column: string; reduce: Reduce; operator: Operator; threshold: number };

export type AlertDocument = {
  title: string;
  query: string;
  parameters: Record<string, string>;
  /** Null for a condition this console does not know. */
  condition: Condition | null;
  everyMinutes: number;
  forSeconds: number;
  onNoData: OnNoData;
  /** The dashboard whose panel the alert was made for. */
  dashboard: string | null;
};

export type QueryParameter = { name: string; type: string; default: string | null };

const isRaw = (v: unknown): v is Raw => typeof v === "object" && v !== null && !Array.isArray(v);
const text = (v: unknown): string => (typeof v === "string" ? v : "");
const number = (v: unknown, otherwise: number): number => (typeof v === "number" && Number.isFinite(v) ? v : otherwise);
const oneOf = <T extends string>(all: readonly T[], v: unknown): T | undefined => all.find((x) => x === v);

function readCondition(v: unknown): Condition | null {
  if (!isRaw(v)) return null;
  if (v.type === "any_rows") return { type: "any_rows" };
  const reduce = oneOf(REDUCES, v.reduce);
  const operator = oneOf(OPERATORS, v.operator);
  if (v.type !== "threshold" || !reduce || !operator || typeof v.threshold !== "number") return null;
  return { type: "threshold", column: text(v.column), reduce, operator, threshold: v.threshold };
}

export function readAlert(document: unknown): AlertDocument {
  const d = isRaw(document) ? document : {};
  const parameters = isRaw(d.parameters) ? d.parameters : {};
  return {
    title: text(d.title),
    query: text(d.saved_query),
    parameters: Object.fromEntries(
      Object.entries(parameters).filter((e): e is [string, string] => typeof e[1] === "string"),
    ),
    condition: readCondition(d.condition),
    everyMinutes: number(d.every_minutes, 0),
    forSeconds: number(d.for_seconds, 0),
    onNoData: oneOf(NO_DATA, d.on_no_data) ?? "no_data",
    dashboard: isRaw(d.panel) ? text(d.panel.dashboard) || null : null,
  };
}

/** What an alert needs of a saved query's document: its text, the compute it names and what it declares. */
export interface QueryText {
  title: string;
  sql: string;
  compute: string | null;
  parameters: QueryParameter[];
}

export function readQuery(document: unknown): QueryText {
  const d = isRaw(document) ? document : {};
  const declared = Array.isArray(d.parameters) ? d.parameters.filter(isRaw) : [];
  return {
    title: text(d.title),
    sql: text(d.sql),
    compute: text(d.compute) || null,
    parameters: declared
      .filter((p) => text(p.name) !== "")
      .map((p) => ({
        name: text(p.name),
        type: text(p.type),
        default: typeof p.default === "string" ? p.default : null,
      })),
  };
}
