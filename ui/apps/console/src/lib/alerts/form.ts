// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The alert form's values, what is wrong with them, and the document they make.
import { readAlert, type OnNoData, type Operator, type Raw, type Reduce } from "./document.ts";
import type { QueryParameter } from "./query.ts";

/** Numbers are kept as the person typed them. */
export type AlertValues = {
  title: string;
  name: string;
  query: string;
  parameters: Record<string, string>;
  kind: "any_rows" | "threshold";
  column: string;
  reduce: Reduce;
  operator: Operator;
  threshold: string;
  every: string;
  hold: string;
  onNoData: OnNoData;
};

export type Problem = "title" | "name" | "query" | "column" | "threshold" | "every" | "hold" | `parameter:${string}`;

export const NAME = /^[a-z][a-z0-9_]{0,63}$/;
const DAY_MINUTES = 1440;

export const emptyAlert = (): AlertValues => ({
  title: "",
  name: "",
  query: "",
  parameters: {},
  kind: "threshold",
  column: "",
  reduce: "first",
  operator: "gt",
  threshold: "",
  every: "60",
  hold: "0",
  onNoData: "no_data",
});

export function valuesOf(name: string, document: unknown): AlertValues {
  const d = readAlert(document);
  const empty = emptyAlert();
  const c = d.condition;
  return {
    ...empty,
    title: d.title,
    name,
    query: d.query,
    parameters: d.parameters,
    ...(c?.type === "any_rows" ? { kind: c.type } : {}),
    ...(c?.type === "threshold"
      ? { kind: c.type, column: c.column, reduce: c.reduce, operator: c.operator, threshold: String(c.threshold) }
      : {}),
    every: String(d.everyMinutes),
    hold: String(d.forSeconds / 60),
    onNoData: d.onNoData,
  };
}

/** A number as a person types one; nothing for an empty field, words, `0x10` or a number past a double. */
export function readNumber(typed: string): number | undefined {
  const t = typed.trim();
  if (!/^[-+]?(\d+(\.\d*)?|\.\d+)([eE][-+]?\d+)?$/.test(t)) return undefined;
  const n = Number(t);
  return Number.isFinite(n) ? n : undefined;
}

export function everyMinutes(v: Pick<AlertValues, "every">): number | undefined {
  const n = readNumber(v.every);
  return n !== undefined && Number.isInteger(n) && n >= 1 && n <= DAY_MINUTES ? n : undefined;
}

/** The hold is typed in minutes and kept in whole seconds. */
export function holdSeconds(v: Pick<AlertValues, "hold">): number | undefined {
  const n = readNumber(v.hold);
  return n !== undefined && n >= 0 && n <= DAY_MINUTES ? Math.round(n * 60) : undefined;
}

/** `declared` is what the chosen query asks for; a parameter it no longer declares is dropped. */
export function check(v: AlertValues, declared: readonly QueryParameter[], creating: boolean): Problem[] {
  const found: Problem[] = [];
  if (!v.title.trim()) found.push("title");
  if (creating && !NAME.test(v.name)) found.push("name");
  if (!v.query) found.push("query");
  for (const p of declared) if (p.default === null && !v.parameters[p.name]) found.push(`parameter:${p.name}`);
  if (v.kind === "threshold") {
    if (!v.column.trim()) found.push("column");
    if (readNumber(v.threshold) === undefined) found.push("threshold");
  }
  if (everyMinutes(v) === undefined) found.push("every");
  if (holdSeconds(v) === undefined) found.push("hold");
  return found;
}

/** The document for values without problems. `before` is the one read: its panel, its destinations and any field this
 * console does not know are kept. */
export function documentOf(v: AlertValues, declared: readonly QueryParameter[], before: Raw = {}): Raw {
  const given = declared.flatMap((p) => (v.parameters[p.name] ? [[p.name, v.parameters[p.name]] as const] : []));
  const kept = Object.entries(before).filter(([field]) => field !== "parameters");
  return {
    version: 1,
    ...Object.fromEntries(kept),
    title: v.title.trim(),
    saved_query: v.query,
    ...(given.length > 0 ? { parameters: Object.fromEntries(given) } : {}),
    condition:
      v.kind === "any_rows"
        ? { type: "any_rows" }
        : {
            type: "threshold",
            column: v.column.trim(),
            reduce: v.reduce,
            operator: v.operator,
            threshold: readNumber(v.threshold),
          },
    every_minutes: everyMinutes(v),
    for_seconds: holdSeconds(v),
    on_no_data: v.onNoData,
  };
}

/** What the server says is wrong with the document, as sentences (`details` of `invalid_request`). */
export function serverProblems(details: unknown): string[] {
  if (!Array.isArray(details)) return [];
  return details.flatMap((d: unknown) => {
    const problem = typeof d === "object" && d !== null ? (d as { problem?: unknown }).problem : undefined;
    return typeof problem === "string" ? [problem] : [];
  });
}
