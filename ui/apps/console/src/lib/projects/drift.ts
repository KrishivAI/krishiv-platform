// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The changes outside a project as table rows, and two values of a field as texts in which the difference shows.
import type { components } from "#lib/api/schema.gen.ts";

export type DriftItem = components["schemas"]["ProjectDriftItem"];
type DriftField = components["schemas"]["ProjectDriftField"];

/** One row of the table: a field that differs, or an object that is gone. */
export type DriftRow = { key: string; address: string; job?: string; gone: boolean; field?: DriftField };

export function driftRows(items: readonly DriftItem[]): DriftRow[] {
  return items.flatMap((item): DriftRow[] => {
    const { address } = item;
    if (item.change === "deleted") return [{ key: address, address, gone: true }];
    const about = { address, gone: false, ...(item.object_id?.startsWith("job_") ? { job: item.object_id } : {}) };
    // An edited object without fields still differs, so it keeps a row.
    if (item.fields.length === 0) return [{ ...about, key: address }];
    // Hidden names all read the same, so a name's rows are numbered within the object.
    const seen = new Map<string, number>();
    return item.fields.map((field) => {
      const nth = seen.get(field.name) ?? 0;
      seen.set(field.name, nth + 1);
      return { ...about, key: JSON.stringify([address, field.name, nth]), field };
    });
  });
}

const MAX = 160;
/** How much of what the two have in common stays before the first difference. */
const LEAD = 40;

const unset = (v: unknown) => v === null || v === undefined;
const plain = (v: unknown) => (typeof v === "string" ? v : JSON.stringify(v));

/** The two values as texts, `undefined` for one that is not set. Texts that would look the same, or empty, are
    quoted; long ones are cut to `max` characters around the first difference. */
export function valueTexts(deployed: unknown, now: unknown, max = MAX): [string | undefined, string | undefined] {
  const set = [deployed, now].filter((v) => !unset(v));
  const texts = set.map((v) => plain(v).trim());
  const quoted = texts.includes("") || (texts.length === 2 && texts[0] === texts[1]);
  const [a, b] = [deployed, now].map((v) => (unset(v) ? undefined : [...(quoted ? JSON.stringify(v) : plain(v))]));
  let from = 0;
  if (a && b && Math.max(a.length, b.length) > max) {
    let same = 0;
    while (same < Math.min(a.length, b.length) && a[same] === b[same]) same++;
    from = Math.max(0, same - LEAD);
  }
  const cut = (chars: string[] | undefined) =>
    chars && (from > 0 ? "…" : "") + chars.slice(from, from + max).join("") + (chars.length > from + max ? "…" : "");
  return [cut(a), cut(b)];
}
