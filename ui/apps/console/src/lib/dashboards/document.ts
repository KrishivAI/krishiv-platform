// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A dashboard's document as the pages draw it. The server keeps it as JSON and a later version may add kinds of
// panel, source, variable or refresh this console does not know: those are read as "unknown" and the rest is drawn.
import type { components } from "#lib/api/schema.gen.ts";

export type DashboardSummary = components["schemas"]["ObjectSummary"];
export type DashboardObject = components["schemas"]["DashboardObject"];
/** `saved`: the state of the saved query that ran, by `savedMark`, where the console itself ran it. */
export type PanelRun = components["schemas"]["PanelRun"] & { saved?: string | undefined };
export type DashboardRun = components["schemas"]["DashboardRun"];

export const GRID_COLUMNS = 12;

export type Grid = { x: number; y: number; w: number; h: number };
export type Source =
  { type: "saved_query"; name: string } | { type: "sql"; sql: string } | { type: "none" } | { type: "unknown" };
export type Viz =
  | { type: "number"; value: string }
  | { type: "line" | "bar"; x: string; y: string[] }
  | { type: "table" }
  | { type: "text"; markdown: string }
  | { type: "unknown" };
export type Panel = { id: string; title: string; grid: Grid; source: Source; viz: Viz };
export type VariableKind =
  { type: "text" } | { type: "list"; values: string[] } | { type: "query"; saved_query: string };
export type Variable = { name: string; label: string; kind: VariableKind; default: string | null };
export type Refresh = "off" | "one_minute" | "five_minutes" | "fifteen_minutes" | "one_hour";
export type Dashboard = {
  title: string;
  compute: string | null;
  time_range: string | null;
  refresh: Refresh;
  variables: Variable[];
  panels: Panel[];
};

type Fields = Record<string, unknown>;
const fields = (v: unknown): Fields => (typeof v === "object" && v !== null ? (v as Fields) : {});
const text = (v: unknown): string => (typeof v === "string" ? v : "");
const orNull = (v: unknown): string | null => (typeof v === "string" ? v : null);
const list = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const texts = (v: unknown): string[] => list(v).filter((x): x is string => typeof x === "string");
const whole = (v: unknown, least: number, most: number): number =>
  typeof v === "number" && Number.isFinite(v) ? Math.min(most, Math.max(least, Math.trunc(v))) : least;

export const REFRESH_MS: Readonly<Record<Refresh, number | false>> = {
  off: false,
  one_minute: 60_000,
  five_minutes: 5 * 60_000,
  fifteen_minutes: 15 * 60_000,
  one_hour: 60 * 60_000,
};

export function readGrid(v: unknown): Grid {
  const g = fields(v);
  const x = whole(g.x, 0, GRID_COLUMNS - 1);
  return { x, y: whole(g.y, 0, 999), w: whole(g.w, 1, GRID_COLUMNS - x), h: whole(g.h, 1, 1_000) };
}

export function readSource(v: unknown): Source {
  const s = fields(v);
  if (s.type === "saved_query") return { type: "saved_query", name: text(s.name) };
  if (s.type === "sql") return { type: "sql", sql: text(s.sql) };
  return { type: s.type === "none" ? "none" : "unknown" };
}

export function readViz(v: unknown): Viz {
  const z = fields(v);
  if (z.type === "number") return { type: "number", value: text(z.value) };
  if (z.type === "line" || z.type === "bar") return { type: z.type, x: text(z.x), y: texts(z.y) };
  if (z.type === "text") return { type: "text", markdown: text(z.markdown) };
  return { type: z.type === "table" ? "table" : "unknown" };
}

function readVariable(v: unknown): Variable[] {
  const f = fields(v);
  const kind = fields(f.kind);
  const name = text(f.name);
  const known: VariableKind | undefined =
    kind.type === "list"
      ? { type: "list", values: texts(kind.values) }
      : kind.type === "query"
        ? { type: "query", saved_query: text(kind.saved_query) }
        : kind.type === "text"
          ? { type: "text" }
          : undefined;
  // A kind this console cannot offer keeps its default: the run names only the variables that were set.
  return name === "" || !known ? [] : [{ name, label: text(f.label) || name, kind: known, default: orNull(f.default) }];
}

/** Where each variable `readDashboard` keeps sits in the stored `variables`: shown filter `i` is stored at `[i]`. */
export const variablePlaces = (document: unknown): number[] =>
  list(fields(document).variables).flatMap((v, at) => (readVariable(v).length > 0 ? [at] : []));

/** A compute's name as the server looks it up: `ETL` and `etl` are one compute. */
export const computeKey = (name: string): string => name.normalize("NFC").toLowerCase().normalize("NFC");

/** The compute a dashboard runs on: its own, else, as on the server, the one named `default` when the person has it. */
export const computeOf = (d: Dashboard, usable: readonly string[]): string | undefined =>
  d.compute ?? usable.find((name) => computeKey(name) === "default");

/** The document, with its panels in reading order (top to bottom, left to right). */
export function readDashboard(document: unknown): Dashboard {
  const d = fields(document);
  const refresh = text(d.refresh);
  return {
    title: text(d.title),
    compute: orNull(d.compute),
    time_range: orNull(d.time_range),
    refresh: Object.hasOwn(REFRESH_MS, refresh) ? (refresh as Refresh) : "off",
    variables: list(d.variables).flatMap(readVariable),
    panels: list(d.panels)
      .map((v): Panel => {
        const p = fields(v);
        return {
          id: text(p.id),
          title: text(p.title),
          grid: readGrid(p.grid),
          source: readSource(p.source),
          viz: readViz(p.viz),
        };
      })
      .filter((p, i, all) => p.id !== "" && all.findIndex((q) => q.id === p.id) === i)
      .sort((a, b) => a.grid.y - b.grid.y || a.grid.x - b.grid.x),
  };
}

/** Whether a panel has rows to read (a text panel has none, and the run leaves it out). */
export const hasRows = (p: Panel): boolean => p.viz.type !== "text" && p.source.type !== "none";
