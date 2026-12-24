// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Table from a file: the parts of the load request (`POST table-loads`), the column types the page offers, and the
// check of the first 1,000 rows against a chosen type. No DOM, no calls. The page writes no SQL: it names the file,
// how it is read, and each column's type, and the server loads it. Nothing is coerced silently: a type that turns
// sampled values into NULL is a choice the person makes, sent as that column's `misfit`.
import type { components } from "../api/schema.gen.ts";

type Schemas = components["schemas"];
export type LoadFormat = Schemas["TableLoadFormat"];
export type LoadColumn = Schemas["TableLoadColumn"];

/** Rows the preview reads. */
export const PREVIEW_ROWS = 1000;

export type FileFormat = "csv" | "json" | "parquet";
export type Separator = "," | ";" | "\t" | "|";
export const SEPARATORS: readonly Separator[] = [",", ";", "\t", "|"];
export const ENCODINGS = ["UTF-8", "ISO-8859-1", "UTF-16"] as const;

/** How the file is read, as the page's controls hold it. */
export interface ReadOptions {
  format: FileFormat;
  header: boolean;
  sep: Separator;
  encoding: (typeof ENCODINGS)[number];
  multiLine: boolean;
}

/** The options a file's name suggests: `.tsv` is CSV with tabs, `.json`/`.jsonl` JSON lines, `.parquet` Parquet. */
export function optionsFor(path: string): ReadOptions {
  const ext = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
  const base: ReadOptions = {
    format: "csv",
    header: true,
    sep: ",",
    encoding: "UTF-8",
    multiLine: false,
  };
  if (ext === "tsv" || ext === "tab") return { ...base, sep: "\t" };
  if (ext === "json" || ext === "jsonl" || ext === "ndjson") return { ...base, format: "json" };
  if (ext === "parquet" || ext === "pq") return { ...base, format: "parquet" };
  return base;
}

/** Whether a file's name says a table can be made from it: where the Files tab offers it. */
export const loadableName = (path: string): boolean => /\.(?:csv|tsv|tab|json|jsonl|ndjson|parquet|pq)$/i.test(path);

/** A path inside a volume: no `.` or `..` part, which would name a file outside it. */
export const insideVolume = (path: string): boolean => !path.split("/").some((part) => part === "." || part === "..");

const ENCODING_NAMES = { "UTF-8": "utf8", "ISO-8859-1": "latin1", "UTF-16": "utf16" } as const;

/** The request's `format`: only the options that format has, since the route refuses the others. */
export function loadFormat(options: ReadOptions): LoadFormat {
  switch (options.format) {
    case "csv":
      return {
        type: "csv",
        header: options.header,
        separator: options.sep,
        encoding: ENCODING_NAMES[options.encoding],
      };
    case "json":
      return { type: "json", multi_line: options.multiLine };
    default:
      return { type: "parquet" };
  }
}

/** The types the column header offers, in Spark's names; a decimal the page proposes or the file has is added. */
export const TYPES = ["string", "bigint", "int", "double", "boolean", "date", "timestamp"] as const;

const INT = /^[+-]?(0|[1-9]\d*)$/;
const NUMBER = /^[+-]?((0|[1-9]\d*)(\.\d*)?|\.\d+)([eE][+-]?\d+)?$/;
const DECIMAL_TYPE = /^decimal\((\d+),\s*(\d+)\)$/;
const DECIMAL_VALUE = /^[+-]?(\d*)(?:\.(\d*))?$/;
const BOOLEAN = new Set(["t", "true", "y", "yes", "1", "f", "false", "n", "no", "0"]);
// As Spark 4.2 casts: a time in range, and a zone (at most 18 hours) only after the seconds.
const ZONE = "Z|[+-](?:(?:0\\d|1[0-7]):?[0-5]\\d|18:?00)";
const TIMESTAMP = new RegExp(
  `^(\\d{4})-(\\d{2})-(\\d{2})(?:[ T](?:[01]\\d|2[0-3]):[0-5]\\d(?::[0-5]\\d(?:\\.\\d{1,9})?(?:${ZONE})?)?)?$`,
);
const INT_RANGE = { bigint: 2n ** 63n, int: 2n ** 31n } as const;

function realDate(y: number, m: number, d: number): boolean {
  // setUTCFullYear, not Date.UTC: Date.UTC reads years 0-99 as 1900-1999.
  const t = new Date(0);
  t.setUTCFullYear(y, m - 1, d);
  return t.getUTCFullYear() === y && t.getUTCMonth() === m - 1 && t.getUTCDate() === d;
}

function parsesAsDate(value: string): boolean {
  // The year has four digits, the month and the day one or two: Spark refuses a longer one ("2026-0001-05").
  const d = /^(\d{4})-(\d{1,2})-(\d{1,2})$/.exec(value);
  return d !== null && realDate(Number(d[1]), Number(d[2]), Number(d[3]));
}

/**
 * Whether the text of one value reads as `type` without becoming NULL. Numbers keep no leading zero (a code such as
 * `02134` stays text); a decimal's whole digits fit its precision less its scale; dates are `yyyy-MM-dd`. Spaces
 * around a value are skipped as `CAST` skips them.
 */
export function fits(value: string, type: string): boolean {
  const v = value.trim();
  switch (type) {
    case "string":
      return true;
    case "bigint":
    case "int": {
      if (!INT.test(v)) return false;
      const n = BigInt(v);
      return n >= -INT_RANGE[type] && n < INT_RANGE[type];
    }
    case "double":
      return NUMBER.test(v);
    case "boolean":
      return BOOLEAN.has(v.toLowerCase());
    case "date":
      return parsesAsDate(v);
    case "timestamp": {
      const t = TIMESTAMP.exec(v);
      return t !== null && realDate(Number(t[1]), Number(t[2]), Number(t[3]));
    }
    default: {
      const d = DECIMAL_TYPE.exec(type);
      const n = DECIMAL_VALUE.exec(v);
      if (d === null) return true; // A type the engine chose and the console does not check: the engine read it so.
      if (n === null || (n[1] === "" && (n[2] ?? "") === "")) return false;
      return n[1]!.replace(/^0+/, "").length <= Number(d[1]) - Number(d[2]);
    }
  }
}

/** Values of one column that would become NULL as `type`: how many, and the first one with its row (from 1). */
export interface BadValues {
  count: number;
  example?: { value: string; row: number };
}

export function badValues(values: readonly (string | null)[], type: string): BadValues {
  let count = 0;
  let example: BadValues["example"];
  values.forEach((v, i) => {
    // A text of only spaces is not NULL: a strict `CAST` to a number or a date fails on it.
    if (v === null || fits(v, type)) return;
    count += 1;
    example ??= { value: v, row: i + 1 };
  });
  return example ? { count, example } : { count };
}

/** At most this share of a column's values may miss a suggested type: past it, the column stays as read. */
const SUGGEST_MISS = 0.05;

/**
 * The type the page proposes for a column the engine read as text: the first of bigint, decimal, double, boolean,
 * date and timestamp that at least 95% of its non-empty values fit. Otherwise the engine's type. A proposal with
 * misses is raised to the person before anything is written. A number that the type would change without a word
 * is not proposed as one: a leading plus sign (a phone number) and more digits than a double keeps stay text.
 */
export function suggestType(values: readonly (string | null)[], engineType: string): string {
  if (engineType !== "string") return engineType;
  const present = values.filter((v): v is string => v !== null && v.trim() !== "");
  if (present.length === 0 || present.some((v) => /^\s*\+/.test(v))) return engineType;
  const share = (type: string) => present.filter((v) => fits(v, type)).length / present.length;
  const enough = (type: string) => share(type) >= 1 - SUGGEST_MISS;
  if (enough("bigint")) return "bigint";
  if (enough("double")) {
    const decimal = decimalFor(present);
    if (decimal !== undefined && enough(decimal)) return decimal;
    return present.filter((v) => fits(v, "double")).every(keptByDouble) ? "double" : engineType;
  }
  for (const type of ["boolean", "date", "timestamp"]) if (enough(type)) return type;
  return engineType;
}

/** The decimal digits every double keeps. */
const DOUBLE_DIGITS = 15;

/**
 * Whether a double holds the number as written, near enough: at most 15 significant digits, and neither past its
 * range (`1e400` becomes Infinity) nor below it (`1e-400` becomes 0).
 */
function keptByDouble(value: string): boolean {
  const digits = significantDigits(value);
  const n = Number(value.trim());
  return digits <= DOUBLE_DIGITS && Number.isFinite(n) && (n !== 0 || digits === 0);
}

/** The digits of a number that carry its value: no sign, point, exponent or zeros at either end. */
function significantDigits(value: string): number {
  const digits = value
    .trim()
    .replace(/[eE].*$/, "")
    .replace(/\D/g, "");
  return digits.replace(/^0+|0+$/g, "").length;
}

/**
 * `decimal(p,s)` for plain numbers, whole ones past bigint too: the most digits after the point (at most 18), at
 * least 10 in all.
 */
function decimalFor(values: readonly string[]): string | undefined {
  let whole = 1;
  let scale = 0;
  for (const v of values) {
    const n = DECIMAL_VALUE.exec(v.trim());
    if (n === null) continue;
    whole = Math.max(whole, n[1]!.replace(/^0+/, "").length);
    scale = Math.max(scale, (n[2] ?? "").length);
  }
  if (scale > 18 || whole + scale > 38) return undefined;
  return `decimal(${Math.min(38, Math.max(10, whole + scale))},${scale})`;
}

/** What happens to values a chosen type cannot hold: they become empty (NULL), the column stays text, or stop. */
export type BadChoice = "empty" | "text" | "stop";

/** One column of the preview as the person set it. */
export interface ColumnPlan {
  name: string;
  /** The engine's type in the preview. */
  read: string;
  /** The type the table gets. */
  type: string;
  /** Set when sampled values miss `type`. */
  choice?: BadChoice;
}

/** The type a column is written with: a "text" choice keeps it a string. */
export function writtenType(c: ColumnPlan): string {
  return c.choice === "text" ? "string" : c.type;
}

/** Types the engine reads and a load does not write, with the type that holds all their values. */
const WIDER: Record<string, string> = {
  float: "double",
  tinyint: "int",
  smallint: "int",
  timestamp_ntz: "timestamp",
};

/** The type a column gets when nobody chose one, or undefined when a load cannot write it (binary, nested). */
export function loadType(read: string): string | undefined {
  const type = WIDER[read] ?? read;
  return (TYPES as readonly string[]).includes(type) || DECIMAL_TYPE.test(type) ? type : undefined;
}

const FRACTIONAL = /^(?:double|float|decimal\b)/;
const INTEGRAL = new Set(["bigint", "int"]);

/**
 * The types the page offers for a column read as `read`, with `extra` (the proposal, the current choice) added. No
 * whole-number type for a column that has fractions: the load's cast cuts 1.5 to 1 past the preview and says nothing.
 */
export function typesFor(read: string, ...extra: readonly string[]): string[] {
  const own = loadType(read);
  if (own === undefined) return [];
  const offered = TYPES.filter((t) => !(FRACTIONAL.test(read) && INTEGRAL.has(t)));
  return [...new Set([own, ...offered, ...extra])];
}

/**
 * The request's `columns`. Every column goes with its type: `misfit` "empty" where the person chose that, otherwise
 * "fail", so a value past the preview that does not fit stops the load. Columns a load cannot write are left out.
 */
export function loadColumns(columns: readonly ColumnPlan[]): LoadColumn[] {
  return columns
    .filter((c) => loadType(c.read) !== undefined)
    .map((c) => ({ name: c.name, type: writtenType(c), misfit: c.choice === "empty" ? "empty" : "fail" }));
}

export type WriteMode = "create" | "append";

/** A table name from a file's name: `Orders 2026.csv` gives `orders_2026`. */
export function tableNameFor(path: string): string {
  const file = path.slice(path.lastIndexOf("/") + 1);
  const stem = file.includes(".") ? file.slice(0, file.lastIndexOf(".")) : file;
  const name = stem
    .toLowerCase()
    .replace(/[^a-z0-9_]+/g, "_")
    .replace(/^_+|_+$/g, "");
  return /^[0-9]/.test(name) ? `t_${name}` : name || "new_table";
}
