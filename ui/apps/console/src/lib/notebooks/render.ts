// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How a Python cell's rich output is shown: the richest form of a
// `display_data` / `execute_result` bundle that the page renders, in Jupyter's order: a table
// (`application/vnd.dataresource+json`, the stored form of a result table), a PNG image, Markdown, then plain
// text. HTML and JavaScript outputs never run on the console's origin: without another form they show a note
// (the sandboxed frame is an open design question). Pure functions, no DOM.
import { type Block, markdown } from "./markdown.ts";

/** Rows a stored table keeps: past them the cell shows "showing 1,000 of N". */
export const TABLE_ROWS = 1000;

export type Rendering =
  | {
      kind: "table";
      columns: string[];
      /** Each column's type, "" where the output does not say. */ types: string[];
      rows: (string | null)[][];
      total: number;
    }
  | { kind: "image"; src: string; width?: number; height?: number; alt: string }
  | { kind: "markdown"; blocks: Block[] }
  | { kind: "text"; text: string }
  | { kind: "script" }
  | { kind: "none" };

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const joined = (v: unknown): string | undefined =>
  typeof v === "string" ? v : Array.isArray(v) ? v.filter((s) => typeof s === "string").join("") : undefined;
const positive = (v: unknown): number | undefined =>
  typeof v === "number" && Number.isFinite(v) && v > 0 ? Math.round(v) : undefined;

/** A cell value as the grid shows it: text as is, anything else but `null` as JSON; `null` the grid shows as NULL. */
export function cellValue(v: unknown): string | null {
  if (v === null || v === undefined) return null;
  if (typeof v === "string") return v;
  if (typeof v === "number" || typeof v === "boolean" || typeof v === "bigint") return String(v);
  return JSON.stringify(v);
}

/**
 * A Table Schema bundle (`{schema: {fields: [{name}]}, data: [{…} | […]]}`) as a grid of at most `TABLE_ROWS` rows;
 * `total` is `metadata.krishiv.total_rows` when the kernel cut the table, else the rows it sent.
 */
export function tableOf(v: unknown, meta: unknown): Extract<Rendering, { kind: "table" }> | undefined {
  if (!isRecord(v) || !isRecord(v.schema) || !Array.isArray(v.schema.fields) || !Array.isArray(v.data))
    return undefined;
  const columns = v.schema.fields.map((f, i) => (isRecord(f) && typeof f.name === "string" ? f.name : `_${i + 1}`));
  const rows = v.data
    .slice(0, TABLE_ROWS)
    .map((r) =>
      Array.isArray(r)
        ? columns.map((_, i) => cellValue(r[i]))
        : isRecord(r)
          ? columns.map((c) => cellValue(r[c]))
          : columns.map(() => cellValue(undefined)),
    );
  const k = isRecord(meta) && isRecord(meta.krishiv) ? meta.krishiv : undefined;
  const total = Math.max(positive(k?.total_rows) ?? 0, v.data.length);
  const types = v.schema.fields.map((f) => (isRecord(f) && typeof f.type === "string" ? f.type : ""));
  return { kind: "table", columns, types, rows, total };
}

const BASE64 = /^[A-Za-z0-9+/\s]*={0,2}\s*$/;

/** A PNG as a `data:` address; `undefined` unless the text is base64 (so nothing else reaches `src`). */
export function pngOf(v: unknown, meta: unknown, alt: string): Extract<Rendering, { kind: "image" }> | undefined {
  const b = joined(v);
  if (b === undefined || b.trim() === "" || !BASE64.test(b)) return undefined;
  const size = isRecord(meta) && isRecord(meta["image/png"]) ? meta["image/png"] : undefined;
  return {
    kind: "image",
    src: `data:image/png;base64,${b.replace(/\s/g, "")}`,
    width: positive(size?.width),
    height: positive(size?.height),
    alt,
  };
}

/** The form a data bundle is shown in; `alt` names an image (from `text/plain`, else the caller's). */
export function rendering(data: Record<string, unknown>, meta: unknown, alt: string): Rendering {
  const plain = joined(data["text/plain"]);
  const table = tableOf(data["application/vnd.dataresource+json"], meta);
  if (table) return table;
  const png = pngOf(data["image/png"], meta, plain?.trim() || alt);
  if (png) return png;
  const md = joined(data["text/markdown"]);
  if (md !== undefined) return { kind: "markdown", blocks: markdown(md) };
  if (plain !== undefined) return { kind: "text", text: plain };
  const scripted = ["text/html", "application/javascript", "application/vnd.jupyter.widget-view+json"];
  if (scripted.some((k) => k in data)) return { kind: "script" };
  return { kind: "none" };
}
