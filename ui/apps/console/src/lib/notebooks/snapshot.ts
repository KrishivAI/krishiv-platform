// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook's results snapshot: one person's outputs, copied when they share them, for everyone who may read the
// file. It never follows a later run, and a cell whose source changed since is shown as an earlier version's result.
// Pure functions over plain data: reads the relay's answer (what it does not know is left out) and turns a cell into
// what the output components draw.
import { emptyOutput, itemOfStored, joinItems, type CellOutput, type OutputItem } from "./outputs.ts";
import { storedSql, type StoredSql } from "./sqlstore.ts";

/** One cell's outputs in the snapshot. */
export interface SnapshotCell {
  /** The hash of the source that ran (`sourceHash`); absent when it is not known. */
  sourceHash?: string;
  /** A SQL cell's result; a Python cell's outputs otherwise. */
  sql?: StoredSql;
  python?: CellOutput;
}

export interface Snapshot {
  /** Who shared it; absent when the person is no longer known. */
  by?: string;
  /** When, as ISO 8601. */
  at: string;
  cells: Record<string, SnapshotCell>;
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** The relay's snapshot answer; `undefined` when it is not one (no time, no cells). */
export function readSnapshotDoc(doc: unknown): Snapshot | undefined {
  if (!isRecord(doc) || !Array.isArray(doc.cells)) return undefined;
  const at = doc.saved_at;
  if (typeof at !== "string" || Number.isNaN(Date.parse(at))) return undefined;
  const name = isRecord(doc.saved_by) ? doc.saved_by.name : undefined;
  const cells: Record<string, SnapshotCell> = {};
  for (const c of doc.cells.filter(isRecord)) {
    const cell = typeof c.cell_id === "string" ? cellOf(c) : undefined;
    if (cell) cells[c.cell_id as string] = cell;
  }
  return { ...(typeof name === "string" && name !== "" ? { by: name } : {}), at, cells };
}

/** A cell's outputs, or `undefined` where it has nothing to show (it still ran, or printed nothing). */
function cellOf(c: Record<string, unknown>): SnapshotCell | undefined {
  const outputs = Array.isArray(c.outputs) ? c.outputs.filter(isRecord) : [];
  const tooLarge = c.too_large === true;
  const lostSome = c.lost === true;
  const hash = typeof c.source_hash === "string" ? { sourceHash: c.source_hash } : {};
  // Only a SQL cell's object has a state (`StoredCell`).
  if (c.state === "running") return undefined;
  if (c.state !== undefined) return { ...hash, sql: storedSql({ outputs, too_large: tooLarge }) };
  let items: OutputItem[] = [];
  for (const o of outputs) {
    const item = itemOfStored(o);
    if (item) items = joinItems(items, item);
  }
  if (items.length === 0 && !tooLarge && !lostSome) return undefined;
  return { ...hash, python: { ...emptyOutput(), items, tooLarge, lostSome } };
}

/** The cell's source is another one than the snapshot's run had; `now` is its hash today, once known. */
export const isStale = (c: SnapshotCell, now: string | undefined): boolean =>
  c.sourceHash !== undefined && now !== undefined && c.sourceHash !== now;
