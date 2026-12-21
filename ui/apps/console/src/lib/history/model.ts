// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The History panel's data: the calls an object's kind gives it, and one change as the lines the panel shows.
import type { components } from "#lib/api/schema.gen.ts";
import { lineDiff, valueLines, type DiffLine } from "#lib/jobs/diff.ts";

type Schemas = components["schemas"];
export type KeptVersion = Schemas["ObjectVersion"];
export type VersionPage = { items: KeptVersion[]; next_page_token?: string | null };
export type Change = Schemas["Change"];

/** What the panel needs of an object's kind; every editable object gives its own. */
export type HistoryCalls = {
  /** The kept versions, newest first. */
  versions: (token: string | undefined) => Promise<VersionPage>;
  /** What changed from one kept version to another. */
  diff: (from: number, to: number) => Promise<Schemas["ObjectDiff"]>;
  /** Saves a kept version as the newest; refused with 412 when somebody saved after `version`. */
  restore: (number: number, version: number) => Promise<unknown>;
};

/** Which two versions are compared: the one before and this one, or this one and the newest. */
export type Against = "before" | "newest";

/** The two versions to compare, older first; nothing where there is no other version. Numbers have no gaps. */
export function pairOf(number: number, newest: number, against: Against): { from: number; to: number } | null {
  if (against === "newest") return number < newest ? { from: number, to: newest } : null;
  return number > 1 ? { from: number - 1, to: number } : null;
}

/** The steps of a change's path, `/panels/revenue/source/sql`. */
export const stepsOf = (path: string): string[] => path.split("/").slice(1);

/** A change as diff lines: the server's line diff of a longer text, else the old value's lines and the new one's. */
export function linesOf(c: Change): DiffLine[] {
  if (!c.lines || c.lines.length === 0) return lineDiff(valueLines(c.before), valueLines(c.after));
  const out: DiffLine[] = [];
  let before = 1;
  let after = 1;
  for (const l of c.lines) {
    // The server leaves out lines far from a change; their numbers show the gap.
    if ((l.before ?? before) > before || (l.after ?? after) > after) out.push({ kind: "gap", text: "…" });
    out.push({ kind: l.kind === "added" ? "add" : l.kind === "removed" ? "del" : "ctx", text: l.text });
    if (l.before != null) before = l.before + 1;
    if (l.after != null) after = l.after + 1;
  }
  return out;
}
