// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Table from a file: the statements the page shows and sends, the
// column types it offers, and the check of the first 1,000 rows against a chosen type. No DOM, no calls. The page
// writes one ordinary statement on the person's compute: `SELECT * FROM read_files(...) LIMIT 1000` to
// preview, then `CREATE TABLE ... AS`, `INSERT INTO ... BY NAME` or `CREATE OR REPLACE TABLE ... AS` with the same
// `read_files(...)`. Nothing is coerced silently: a type that turns sampled values into NULL is a choice the person
// makes, and the cast it writes (`try_cast`, `try_to_date`) is the one that choice names.
import { qualified, quotePart } from "./names.ts";

/** Rows the preview reads. */
export const PREVIEW_ROWS = 1000;

export type FileFormat = "csv" | "json" | "parquet";
export type Separator = "," | ";" | "\t" | "|";
export type DatePattern = "yyyy-MM-dd" | "dd/MM/yyyy" | "MM/dd/yyyy";
export const SEPARATORS: readonly Separator[] = [",", ";", "\t", "|"];
export const ENCODINGS = ["UTF-8", "ISO-8859-1", "UTF-16"] as const;
export const DATE_PATTERNS: readonly DatePattern[] = ["yyyy-MM-dd", "dd/MM/yyyy", "MM/dd/yyyy"];

/** How the file is read: `read_files`' options, plus the shape dates have, which the date casts use. */
export interface ReadOptions {
  format: FileFormat;
  header: boolean;
  sep: Separator;
  encoding: (typeof ENCODINGS)[number];
  multiLine: boolean;
  dates: DatePattern;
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
    dates: "yyyy-MM-dd",
  };
  if (ext === "tsv" || ext === "tab") return { ...base, sep: "\t" };
  if (ext === "json" || ext === "jsonl" || ext === "ndjson") return { ...base, format: "json" };
  if (ext === "parquet" || ext === "pq") return { ...base, format: "parquet" };
  return base;
}

/** A SQL string literal as Spark reads one (backslash escapes on): `'it\'s'`. */
export function sqlString(text: string): string {
  const escaped = text
    .replaceAll("\\", "\\\\")
    .replaceAll("'", "\\'")
    .replaceAll("\t", "\\t")
    .replaceAll("\n", "\\n")
    .replaceAll("\r", "\\r");
  return `'${escaped}'`;
}

/** A path inside a volume: no `.` or `..` part, which would name a file outside it. */
export const insideVolume = (path: string): boolean => !path.split("/").some((part) => part === "." || part === "..");

/** A volume file's path as statements name it: `/Volumes/<catalog>/<schema>/<volume>/<path>`. */
export function volumePath(volume: readonly string[], path: string): string {
  return `/Volumes/${[...volume, ...path.split("/").filter(Boolean)].join("/")}`;
}

/** `read_files('/Volumes/...', format => 'csv', header => true, sep => ',', encoding => 'UTF-8')`. */
export function readFilesCall(path: string, options: ReadOptions): string {
  const args = [sqlString(path), `format => ${sqlString(options.format)}`];
  if (options.format === "csv") {
    args.push(
      `header => ${options.header}`,
      `sep => ${sqlString(options.sep)}`,
      `encoding => ${sqlString(options.encoding)}`,
    );
  } else if (options.format === "json") {
    args.push(`multiLine => ${options.multiLine}`);
  }
  return `read_files(${args.join(", ")})`;
}

/** Step 2's statement. */
export function previewText(path: string, options: ReadOptions): string {
  return `SELECT * FROM ${readFilesCall(path, options)} LIMIT ${PREVIEW_ROWS}`;
}

/** The types the column header offers, in Spark's names; the engine's own type is added when it is not here. */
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

function parsesAsDate(value: string, pattern: DatePattern): boolean {
  const sep = pattern === "yyyy-MM-dd" ? "-" : "/";
  const bits = value.split(sep);
  // The year has four digits, the month and the day one or two: Spark refuses a longer one ("2026-0001-05").
  const year = pattern === "yyyy-MM-dd" ? 0 : 2;
  if (bits.length !== 3 || !bits.every((b, i) => (i === year ? /^\d{4}$/ : /^\d{1,2}$/).test(b))) return false;
  const [a, b, c] = bits.map(Number) as [number, number, number];
  if (pattern === "yyyy-MM-dd") return realDate(a, b, c);
  return pattern === "dd/MM/yyyy" ? realDate(c, b, a) : realDate(c, a, b);
}

/**
 * Whether the text of one value reads as `type` without becoming NULL. Numbers keep no leading zero (a code such as
 * `02134` stays text); a decimal's whole digits fit its precision less its scale; dates follow `dates`. Spaces around
 * a value are skipped as `CAST` skips them, but not by `to_date` with a pattern.
 */
export function fits(value: string, type: string, dates: DatePattern): boolean {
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
      return parsesAsDate(dates === "yyyy-MM-dd" ? v : value, dates);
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

export function badValues(values: readonly (string | null)[], type: string, dates: DatePattern): BadValues {
  let count = 0;
  let example: BadValues["example"];
  values.forEach((v, i) => {
    // A text of only spaces is not NULL: a strict `CAST` to a number or a date fails on it.
    if (v === null || fits(v, type, dates)) return;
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
export function suggestType(values: readonly (string | null)[], engineType: string, dates: DatePattern): string {
  if (engineType !== "string") return engineType;
  const present = values.filter((v): v is string => v !== null && v.trim() !== "");
  if (present.length === 0 || present.some((v) => /^\s*\+/.test(v))) return engineType;
  const share = (type: string) => present.filter((v) => fits(v, type, dates)).length / present.length;
  const enough = (type: string) => share(type) >= 1 - SUGGEST_MISS;
  if (enough("bigint")) return "bigint";
  if (enough("double")) {
    const decimal = decimalFor(present);
    if (decimal !== undefined && enough(decimal)) return decimal;
    return present.filter((v) => fits(v, "double", dates)).every(keptByDouble) ? "double" : engineType;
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

/** The pattern written: one letter reads one or two digits (`5/1/2026`), two letters exactly two. */
const SQL_PATTERN: Record<Exclude<DatePattern, "yyyy-MM-dd">, string> = {
  "dd/MM/yyyy": "d/M/yyyy",
  "MM/dd/yyyy": "M/d/yyyy",
};

const INTEGRAL = new Set(["bigint", "int"]);
const FRACTIONAL = /^(?:double|float|decimal\b)/;

function columnExpr(c: ColumnPlan, dates: DatePattern): string {
  const name = quotePart(c.name);
  const type = writtenType(c);
  if (type === c.read) return name;
  const lenient = c.choice === "empty";
  if (INTEGRAL.has(type) && FRACTIONAL.test(c.read)) {
    // A cast cuts 1.5 to 1, where the check above calls it a value the type cannot hold: the statement does as
    // the check says, a NULL for "empty" and an error for "stop".
    const whole = `${name} % 1 = 0`;
    const cast = `${lenient ? "try_cast" : "CAST"}(${name} AS ${type})`;
    const other = lenient
      ? ""
      : ` WHEN ${name} IS NOT NULL THEN raise_error(${sqlString(`${c.name}: not a whole number`)})`;
    return `CASE WHEN ${whole} THEN ${cast}${other} END AS ${name}`;
  }
  if (type === "date" && dates !== "yyyy-MM-dd") {
    return `${lenient ? "try_to_date" : "to_date"}(${name}, ${sqlString(SQL_PATTERN[dates])}) AS ${name}`;
  }
  return `${lenient ? "try_cast" : "CAST"}(${name} AS ${type}) AS ${name}`;
}

/** `*` when every column keeps the type it was read with, otherwise each column with its cast. */
export function selectList(columns: readonly ColumnPlan[], dates: DatePattern): string {
  if (columns.every((c) => writtenType(c) === c.read)) return "*";
  return columns.map((c) => columnExpr(c, dates)).join(",\n       ");
}

export type WriteMode = "create" | "append" | "replace";

/**
 * Step 3's statement, the one shown and the one sent: create, append (columns matched by name) or replace. Rows
 * past the preview are checked by the engine when it runs: a strict `CAST` fails the statement on a value that
 * does not fit, so only an "empty" choice turns values into NULL. That holds with `spark.sql.ansi.enabled` on, the
 * default; a compute with it off gives NULL for such a value past the preview.
 */
export function targetText(
  target: readonly [string, string, string],
  mode: WriteMode,
  columns: readonly ColumnPlan[],
  path: string,
  options: ReadOptions,
): string {
  const name = qualified(...target);
  const head =
    mode === "append"
      ? `INSERT INTO ${name} BY NAME`
      : `${mode === "replace" ? "CREATE OR REPLACE" : "CREATE"} TABLE ${name} AS`;
  return `${head}\nSELECT ${selectList(columns, options.dates)}\nFROM ${readFilesCall(path, options)}`;
}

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
