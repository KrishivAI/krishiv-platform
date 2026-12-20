// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the server would refuse in a dashboard's document, found before the save so that it is named beside its
// field. The rules are those of the server's own check; it stays the one that decides.
import { GRID_COLUMNS, readGrid, readSource, readViz } from "./document.ts";
import { MAX_PANELS, MAX_ROWS, MAX_VARIABLES, overlap, panelsOf, variablesOf, type Raw } from "./edit.ts";
import { readRange } from "./choices.ts";

export type Problem = {
  what:
    | "title"
    | "panels"
    | "variables"
    | "range"
    | "query"
    | "sql"
    | "value"
    | "across"
    | "series"
    | "place"
    | "name"
    | "taken"
    | "reserved"
    | "values"
    | "default";
  /** The panel's id, when the problem is in one. */
  panel?: string;
  /** The filter's place in the list: its name may be what is wrong. */
  variable?: number;
};

export const NAME = /^[a-z][a-z0-9_]{0,63}$/;
const RESERVED = ["time_from", "time_to"];
const MAX_SQL = 1024 * 1024;

const text = (v: unknown): string => (typeof v === "string" ? v : "");
const empty = (v: string): boolean => v.trim() === "";

function panelProblems(p: Raw, i: number, all: readonly Raw[]): Problem["what"][] {
  const found: Problem["what"][] = [];
  const source = readSource(p.source);
  const viz = readViz(p.viz);
  if (source.type === "saved_query" && empty(source.name)) found.push("query");
  if (source.type === "sql" && (empty(source.sql) || new Blob([source.sql]).size > MAX_SQL)) found.push("sql");
  if (viz.type === "number" && empty(viz.value)) found.push("value");
  if (viz.type === "line" || viz.type === "bar") {
    if (empty(viz.x)) found.push("across");
    if (viz.y.length === 0 || viz.y.some(empty)) found.push("series");
  }
  const g = readGrid(p.grid);
  const over = all.slice(0, i).some((o) => overlap(readGrid(o.grid), g));
  if (g.x + g.w > GRID_COLUMNS || g.y + g.h > MAX_ROWS || over) found.push("place");
  return found;
}

function variableProblems(v: Raw, i: number, all: readonly Raw[]): Problem["what"][] {
  const found: Problem["what"][] = [];
  const name = text(v.name);
  if (!NAME.test(name)) found.push("name");
  else if (RESERVED.includes(name)) found.push("reserved");
  else if (all.findIndex((o) => o.name === name) < i) found.push("taken");
  const kind = (v.kind ?? {}) as Raw;
  if (kind.type === "query" && empty(text(kind.saved_query))) found.push("query");
  if (kind.type === "list") {
    const values = Array.isArray(kind.values) ? kind.values : [];
    if (values.length === 0) found.push("values");
    else if (typeof v.default === "string" && !values.includes(v.default)) found.push("default");
  }
  return found;
}

export function problems(doc: Raw): Problem[] {
  const panels = panelsOf(doc);
  const variables = variablesOf(doc);
  return [
    ...(empty(text(doc.title)) ? [{ what: "title" } as const] : []),
    ...(typeof doc.time_range === "string" && !readRange(doc.time_range) ? [{ what: "range" } as const] : []),
    ...(panels.length > MAX_PANELS ? [{ what: "panels" } as const] : []),
    ...(variables.length > MAX_VARIABLES ? [{ what: "variables" } as const] : []),
    ...panels.flatMap((p, i) => panelProblems(p, i, panels).map((what) => ({ what, panel: text(p.id) }))),
    ...variables.flatMap((v, variable) => variableProblems(v, variable, variables).map((what) => ({ what, variable }))),
  ];
}
