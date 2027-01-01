// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The dashboard's values for a saved query, to look at its rows before the panel is saved. A dashboard's run gives them
// to its queries on the server (`values.rs`); the preview is a statement of its own, which takes the same values beside
// its text, never in it. The rules follow the server's; a query it would refuse is not run here.
import { isDay, isTime, readRange, utcOf, type Choices } from "./choices.ts";
import type { Dashboard } from "./document.ts";

type Fields = Record<string, unknown>;
const fields = (v: unknown): Fields => (typeof v === "object" && v !== null ? (v as Fields) : {});

const MINUTES = { m: 1, h: 60, d: 1_440, w: 10_080 } as const;

/** A period's two instants, the end not in it. */
export function instantsOf(range: string | null, now: number): { from: string; to: string } | null {
  const r = readRange(range);
  if (!r) return null;
  if ("from" in r) return { from: utcOf(r.from), to: utcOf(r.to) };
  const from = new Date(now - r.last * MINUTES[r.unit] * 60_000);
  return Number.isFinite(from.getTime()) ? { from: from.toISOString(), to: new Date(now).toISOString() } : null;
}

/** A parameter's value as a statement takes it. */
export type Value = { value: string | number | boolean | null; type: string };
/** A text to run, and the values of the names it reads. */
export type Bound = { text: string; parameters: Record<string, Value> };

const same = (text: string) => text;
/** What a `BIGINT` holds. */
const isLong = (text: string) => BigInt.asIntN(64, BigInt(text)) === BigInt(text);
/** `accepts`: the form of a value; `holds`: whether one of that form is a value, as the server finds when it reads it. */
type Type = { sql: string; accepts: RegExp; holds?: (text: string) => boolean; read: (text: string) => Value["value"] };
const TYPES: Readonly<Record<string, Type>> = {
  string: { sql: "STRING", accepts: /^[^]*$/, read: same },
  // As text: a number here would lose the digits after the sixteenth.
  long: { sql: "BIGINT", accepts: /^[+-]?0*\d{1,19}$/, holds: isLong, read: same },
  double: { sql: "DOUBLE", accepts: /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/, read: Number },
  boolean: { sql: "BOOLEAN", accepts: /^(true|false)$/, read: (text) => text === "true" },
  date: { sql: "DATE", accepts: /^\d{4}-\d{2}-\d{2}$/, holds: isDay, read: same },
  timestamp: {
    sql: "TIMESTAMP",
    accepts: /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}(:\d{2}(\.\d{1,9})?)?(Z|[+-]\d{2}:\d{2})$/,
    holds: isTime,
    // The server's run cuts a finer time to microseconds; a statement of its own is refused for one.
    read: (text) => text.replace(/(\.\d{6})\d+/, "$1"),
  },
};

/** The parameter's value; null when nothing gives it one or it is not of its type. */
function valueOf(p: Fields, d: Dashboard, c: Choices, now: number): Value | null {
  const type = TYPES[String(p.type)];
  if (!type) return null;
  const name = String(p.name);
  const as = (text: string): Value | null => {
    if (!type.accepts.test(text) || type.holds?.(text) === false) return null;
    const value = type.read(text);
    return value === Infinity || value === -Infinity ? null : { value, type: type.sql };
  };
  const variable = d.variables.find((v) => v.name === name);
  if (variable) {
    const value = (Object.hasOwn(c.variables, name) ? c.variables[name] : undefined) ?? variable.default;
    if (value !== null) return as(value);
    if (variable.kind.type !== "text") return { value: null, type: type.sql };
  }
  const at = isPeriod(name) ? instantsOf(c.range ?? d.time_range, now) : null;
  if (at) {
    const instant = name === "time_from" ? at.from : at.to;
    return p.type === "timestamp" ? as(instant) : p.type === "date" ? as(instant.slice(0, 10)) : null;
  }
  if (typeof p.default === "string") return as(p.default);
  return variable && p.type === "string" ? as("") : null;
}

const isPeriod = (name: string) => name === "time_from" || name === "time_to";

/** What a name can stand in without being read: texts, names in backticks and comments, as the engine's lexer splits
 * them. One that does not end goes to the end of the text. Of a block comment (a hint, `/*+`, is none) only the start. */
const PARTS = new RegExp(
  [
    // `r'…'` has no escapes.
    String.raw`(?<!\w)[rR](?:'[^']*'|"[^"]*")`,
    String.raw`'(?:[^'\\]|\\[^])*(?:'|\\?$)|"(?:[^"\\]|\\[^])*(?:"|\\?$)`,
    String.raw`\$(?<tag>[A-Za-z]*)\$[^]*?(?:\$\k<tag>\$|$)`,
    "`[^`]*(?:`|$)",
    String.raw`--[^\n]*`,
    String.raw`(?<comment>/\*(?!\+))`,
    String.raw`(?<![:\w]):(?<name>[A-Za-z_]\w*)`,
  ].join("|"),
  "g",
);

/** Where the block comment that starts at `from` ends, with those in it, however deep. */
function commentEnd(sql: string, from: number): number {
  const marks = /\/\*(?!\+)|\*\//g;
  marks.lastIndex = from;
  let open = 0;
  for (let mark = marks.exec(sql); mark; mark = marks.exec(sql)) {
    open += mark[0] === "*/" ? -1 : 1;
    if (open === 0) return marks.lastIndex;
  }
  return sql.length;
}

/** The names a text reads values by (`:region`), those in its texts and comments left out. */
export function namesIn(sql: string): Set<string> {
  const names = new Set<string>();
  const parts = new RegExp(PARTS);
  for (let part = parts.exec(sql); part; part = parts.exec(sql)) {
    const { name, comment } = part.groups ?? {};
    if (name !== undefined) names.add(name);
    if (comment !== undefined) parts.lastIndex = commentEnd(sql, part.index);
  }
  return names;
}

const declared = (document: unknown): Fields[] => {
  const { parameters } = fields(document);
  return (Array.isArray(parameters) ? parameters : []).map(fields);
};

/** A period's end that no filter of its own gives. */
const fromPeriod = (name: string, d: Dashboard) => isPeriod(name) && !d.variables.some((v) => v.name === name);

/** Whether a saved query reads the dashboard's period: its rows change with it. */
export function readsPeriod(document: unknown, d: Dashboard): boolean {
  const { sql } = fields(document);
  return typeof sql === "string" && [...namesIn(sql)].some((name) => fromPeriod(name, d));
}

/** An end of the period that is no time (a text, a number) and has a value of its own. */
const otherEnd = (p: Fields) => typeof p.default === "string" && p.type !== "timestamp" && p.type !== "date";

/** Whether a saved query runs only as long as the dashboard has no period: an end of it is no time. */
export const refusesPeriod = (document: unknown, d: Dashboard): boolean =>
  declared(document).some((p) => otherEnd(p) && fromPeriod(String(p.name), d));

/**
 * Whether a saved query cannot do without the dashboard's period: it reads it, or declares an end of it without a value
 * of its own, which the server wants whether it is read or not. An end that is no time (a text, a number) takes no
 * period: with a value of its own the query runs only without one.
 */
export function needsPeriod(document: unknown, d: Dashboard): boolean {
  const all = declared(document);
  const other = (name: string) => all.some((p) => p.name === name && otherEnd(p));
  const { sql } = fields(document);
  return [
    ...(typeof sql === "string" ? namesIn(sql) : []),
    ...all.flatMap((p) => (typeof p.default === "string" ? [] : [String(p.name)])),
  ].some((name) => fromPeriod(name, d) && !other(name));
}

/** Whether an end of the period has a value of the query's own, which it reads as long as the dashboard has no period. */
export const ownPeriod = (document: unknown, d: Dashboard): boolean =>
  declared(document).some((p) => typeof p.default === "string" && fromPeriod(String(p.name), d));

/** Whether every name a text reads has a value. */
export const complete = (query: Bound | null): query is Bound =>
  query !== null && [...namesIn(query.text)].every((name) => Object.hasOwn(query.parameters, name));

/**
 * The text of a saved query's document, as it is saved, with its parameters' values. Null when a declared parameter has
 * no value of its type, read or not: the server's run refuses that. A name that is not declared gets no value.
 */
export function withValues(document: unknown, d: Dashboard, c: Choices, now: number): Bound | null {
  const { sql } = fields(document);
  const parameters: [string, Value][] = [];
  for (const p of declared(document)) {
    const value = valueOf(p, d, c, now);
    if (!value) return null;
    parameters.push([String(p.name), value]);
  }
  return { text: typeof sql === "string" ? sql : "", parameters: Object.fromEntries(parameters) };
}
