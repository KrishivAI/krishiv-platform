// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A saved query with the dashboard's values in it, to look at before the panel is saved. A dashboard's run binds
// them on the server (`values.rs`), but a statement of its own takes none, so for the preview each `:name` becomes a
// literal of the parameter's type. The rules follow the server's; what it would refuse stays as it is, and the query
// is then not run here.
import { readRange, type Choices } from "./choices.ts";
import type { Dashboard } from "./document.ts";

type Fields = Record<string, unknown>;
const fields = (v: unknown): Fields => (typeof v === "object" && v !== null ? (v as Fields) : {});

const MINUTES = { m: 1, h: 60, d: 1_440, w: 10_080 } as const;

/** A period's two instants, the end not in it. */
export function instantsOf(range: string | null, now: number): { from: string; to: string } | null {
  const r = readRange(range);
  if (!r) return null;
  if ("from" in r) return { from: new Date(r.from).toISOString(), to: new Date(r.to).toISOString() };
  const from = new Date(now - r.last * MINUTES[r.unit] * 60_000);
  return Number.isFinite(from.getTime()) ? { from: from.toISOString(), to: new Date(now).toISOString() } : null;
}

const quoted = (text: string) => `'${text.replace(/\\/g, "\\\\").replace(/'/g, "\\'")}'`;

const TYPES: Readonly<Record<string, { sql: string; accepts: RegExp }>> = {
  string: { sql: "STRING", accepts: /^[^]*$/ },
  long: { sql: "BIGINT", accepts: /^[+-]?\d{1,19}$/ },
  double: { sql: "DOUBLE", accepts: /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/ },
  boolean: { sql: "BOOLEAN", accepts: /^(true|false)$/ },
  date: { sql: "DATE", accepts: /^\d{4}-\d{2}-\d{2}$/ },
  timestamp: { sql: "TIMESTAMP", accepts: /^\d{4}-\d{2}-\d{2}T[\d:.]+(Z|[+-]\d{2}:\d{2})$/ },
};

/** The parameter's value as SQL; null when nothing gives it one or it is not of its type. */
function literal(p: Fields, d: Dashboard, c: Choices, now: number): string | null {
  const type = TYPES[String(p.type)];
  if (!type) return null;
  const name = String(p.name);
  const as = (text: string) => (type.accepts.test(text) ? `CAST(${quoted(text)} AS ${type.sql})` : null);
  const variable = d.variables.find((v) => v.name === name);
  if (variable) {
    const value = (Object.hasOwn(c.variables, name) ? c.variables[name] : undefined) ?? variable.default;
    if (value !== null) return as(value);
    if (variable.kind.type !== "text") return `CAST(NULL AS ${type.sql})`;
  }
  const at = name === "time_from" || name === "time_to" ? instantsOf(c.range ?? d.time_range, now) : null;
  if (at) {
    const instant = name === "time_from" ? at.from : at.to;
    return p.type === "timestamp" ? as(instant) : p.type === "date" ? as(instant.slice(0, 10)) : null;
  }
  if (typeof p.default === "string") return as(p.default);
  return variable && p.type === "string" ? "''" : null;
}

const PARTS = /'(?:[^'\\]|\\[^])*'|"(?:[^"\\]|\\[^])*"|`[^`]*`|--[^\n]*|\/\*[^]*?\*\/|(?<![:\w]):([A-Za-z_]\w*)/g;

/** Whether a saved query reads the dashboard's period: `:time_from` or `:time_to`, which no filter of its own gives. */
export function readsPeriod(document: unknown, d: Dashboard): boolean {
  const { sql } = fields(document);
  if (typeof sql !== "string") return false;
  return [...sql.matchAll(PARTS)].some(
    ([, name]) => (name === "time_from" || name === "time_to") && !d.variables.some((v) => v.name === name),
  );
}

/**
 * The text of a saved query's document with its parameters' values in place. Null when a declared parameter has no
 * value of its type, read or not: the server's run refuses that. A name that is not declared stays `:name`.
 */
export function withValues(document: unknown, d: Dashboard, c: Choices, now: number): string | null {
  const { sql, parameters } = fields(document);
  if (typeof sql !== "string") return "";
  const known = (Array.isArray(parameters) ? parameters : []).map(fields);
  const values = new Map(known.map((p) => [String(p.name), literal(p, d, c, now)]));
  if ([...values.values()].includes(null)) return null;
  return sql.replace(PARTS, (whole: string, name: string | undefined) => values.get(name ?? "") ?? whole);
}
