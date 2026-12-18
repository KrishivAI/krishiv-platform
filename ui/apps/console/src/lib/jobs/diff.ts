// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The changed parts of a job's definition (Compare runs): what a field's name says, its value as lines, the line diff.

/** A changed field of the definition: a task (whole or one field), a parameter's default, or a field of the job. */
export type Field =
  { kind: "task"; task: string; part?: string } | { kind: "parameter"; name: string } | { kind: "job"; name: string };

export function fieldOf(field: string): Field {
  if (field.startsWith("tasks.")) {
    const [task = "", ...rest] = field.slice("tasks.".length).split(".");
    return rest.length > 0 ? { kind: "task", task, part: rest.join(".") } : { kind: "task", task };
  }
  if (field.startsWith("parameters.")) return { kind: "parameter", name: field.slice("parameters.".length) };
  return { kind: "job", name: field };
}

/** A value as lines: text as it is, a list of texts (a task's statements) one after the other, the rest as JSON. */
export function valueLines(v: unknown): string[] {
  if (v === undefined || v === null) return [];
  if (typeof v === "string") return v.split("\n");
  if (Array.isArray(v) && v.every((x) => typeof x === "string")) return v.flatMap((x) => x.split("\n"));
  return JSON.stringify(v, null, 2).split("\n");
}

export type DiffLine = { kind: "ctx" | "del" | "add" | "gap"; text: string };

/** Lines kept around a change. */
const CONTEXT = 3;
/** The largest table of line pairs; past it the changed part shows whole, old then new. */
const MAX_PAIRS = 1_000_000;

/** The line diff of two texts: the shortest edit, with three lines around each change and a gap for the rest. */
export function lineDiff(a: readonly string[], b: readonly string[]): DiffLine[] {
  let from = 0;
  while (from < a.length && from < b.length && a[from] === b[from]) from++;
  let endA = a.length;
  let endB = b.length;
  while (endA > from && endB > from && a[endA - 1] === b[endB - 1]) {
    endA--;
    endB--;
  }
  const lines: DiffLine[] = a.slice(0, from).map((text) => ({ kind: "ctx", text }));
  lines.push(...middle(a.slice(from, endA), b.slice(from, endB)));
  lines.push(...a.slice(endA).map((text): DiffLine => ({ kind: "ctx", text })));
  return folded(lines);
}

function middle(a: readonly string[], b: readonly string[]): DiffLine[] {
  const del = (text: string): DiffLine => ({ kind: "del", text });
  const add = (text: string): DiffLine => ({ kind: "add", text });
  if (a.length * b.length > MAX_PAIRS) return [...a.map(del), ...b.map(add)];
  // common[i][j]: the longest common part of a from i and b from j.
  const common = Array.from({ length: a.length + 1 }, () => new Uint32Array(b.length + 1));
  const at = (i: number, j: number) => common[i]?.[j] ?? 0;
  for (let i = a.length - 1; i >= 0; i--) {
    const row = common[i];
    if (!row) continue;
    for (let j = b.length - 1; j >= 0; j--) {
      row[j] = a[i] === b[j] ? at(i + 1, j + 1) + 1 : Math.max(at(i + 1, j), at(i, j + 1));
    }
  }
  const out: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length || j < b.length) {
    const x = a[i];
    const y = b[j];
    if (x !== undefined && x === y) {
      out.push({ kind: "ctx", text: x });
      i++;
      j++;
    } else if (x !== undefined && (y === undefined || at(i + 1, j) >= at(i, j + 1))) {
      out.push(del(x));
      i++;
    } else if (y !== undefined) {
      out.push(add(y));
      j++;
    }
  }
  return out;
}

function folded(lines: readonly DiffLine[]): DiffLine[] {
  const near = new Set<number>();
  lines.forEach((l, i) => {
    if (l.kind !== "ctx") for (let k = i - CONTEXT; k <= i + CONTEXT; k++) near.add(k);
  });
  const out: DiffLine[] = [];
  lines.forEach((l, i) => {
    if (near.has(i)) out.push(l);
    else if (out.at(-1)?.kind !== "gap") out.push({ kind: "gap", text: "…" });
  });
  return out;
}
