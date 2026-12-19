// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a Python cell shows ("the page's view"): the outputs of one execution,
// built from the stored object and the bridge's numbered messages, so that a reconnect shows every message once.
// Pure functions over plain data: the page keeps one `CellOutput` per cell. No DOM, no calls.
import type { CellTableRow, Numbering } from "./wire.ts";

/** The part of a Jupyter message the output rules read. */
export interface OutputMessage {
  header: { msg_type: string };
  content: Record<string, unknown>;
}

/** One output as nbformat writes it, reduced to what the page shows (`render.ts` picks a data bundle's form). */
export type OutputItem = (
  | { type: "stream"; name: "stdout" | "stderr"; text: string }
  | { type: "data"; data: Record<string, unknown>; meta?: Record<string, unknown>; result?: boolean }
  | { type: "error"; ename: string; evalue: string; traceback: string[] }
) & {
  /** Shown as "not stored": the rest of a run whose stored object another run took. */
  notStored?: boolean;
};

export interface CellOutput {
  /** The execution shown (an `execute_request`'s msg id); absent before any. */
  execution?: string;
  kernelNo?: number;
  execNo?: number;
  /** The highest number of `execution` shown; -1 when none is (0 is the start, which has no output). */
  seq: number;
  /** The shown execution was seen from its start on this page, not read from the store. */
  fromStart: boolean;
  items: OutputItem[];
  /** Messages the bridge's cap dropped before they were stored ("lost while you were away"). */
  lost: number;
  /** The stored object says that messages were dropped, without how many. */
  lostSome?: boolean;
  /** A `clear_output` with `wait`: the next output clears first. */
  clearNext?: boolean;
  /**
   * Numbered messages of other executions, shown as not stored, kept with their numbers: a later read that changes
   * the shown execution shows those of the object's execution above its number.
   */
  kept: { n: Numbering; item: OutputItem }[];
  /**
   * The shown execution's messages since a gap, held while the stored object is read: shown after it, so what the
   * object holds between is not skipped. Absent when no such read is on its way.
   */
  held?: { n: Numbering; msg: OutputMessage }[];
  /** Executions read again for a reason of the current connection: one read each. */
  readFor: string[];
  /** The hash of the source the stored object's run ran (`sourceHash`), to tell results of an earlier version. */
  sourceHash?: string;
  /** The relay stopped keeping the run's output at its cap: "run again to see it". */
  tooLarge?: boolean;
}

export const emptyOutput = (): CellOutput => ({ seq: -1, fromStart: false, items: [], lost: 0, kept: [], readFor: [] });

/** The stored object of a Python cell (the relay's outputs read, `#lib/notebooks/calls.ts`). */
export interface StoredObject {
  execution: string;
  kernel_no: number;
  exec_no: number;
  seq: number;
  outputs: unknown[];
  /** The cap dropped messages before they were stored; left out when none were. */
  lost?: boolean;
  /** `sourceHash` of the source that ran. */
  source_hash?: string;
  /** The run passed a cap; the object keeps its numbers and no outputs. */
  too_large?: boolean;
}

/** SHA-256 of the cell's source as UTF-8, lower-case hex: the hash a stored object carries. */
export async function sourceHash(source: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(source));
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * The outputs a file carries in its cells (the relay's `?embedded_outputs=true` read), by the
 * page's cell id: the file's own ids, or (`loadIds`, cells given new ids at the read) the id of the cell at the same
 * place when the file was read. Cells without outputs are left out.
 */
export function fileOutputs(doc: unknown, loadIds?: readonly string[]): Record<string, OutputItem[]> {
  const found: Record<string, OutputItem[]> = {};
  if (!isRecord(doc) || !Array.isArray(doc.cells)) return found;
  doc.cells.filter(isRecord).forEach((c, i) => {
    const id = loadIds ? loadIds[i] : c.id;
    if (typeof id !== "string" || !Array.isArray(c.outputs)) return;
    let items: OutputItem[] = [];
    for (const o of c.outputs) {
      const item = itemOfStored(o);
      if (item) items = joinItems(items, item);
    }
    if (items.length > 0) found[id] = items;
  });
  return found;
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const text = (v: unknown): string =>
  typeof v === "string" ? v : Array.isArray(v) ? v.filter((s) => typeof s === "string").join("") : "";

const meta = (o: Record<string, unknown>) => (isRecord(o.metadata) ? { meta: o.metadata } : {});

/** An nbformat output (stored object) as an item; `undefined` for one the page does not show. */
export function itemOfStored(o: unknown): OutputItem | undefined {
  if (!isRecord(o)) return undefined;
  switch (o.output_type) {
    case "stream":
      return { type: "stream", name: o.name === "stderr" ? "stderr" : "stdout", text: text(o.text) };
    case "execute_result":
      return isRecord(o.data) ? { type: "data", data: o.data, ...meta(o), result: true } : undefined;
    case "display_data":
      return isRecord(o.data) ? { type: "data", data: o.data, ...meta(o) } : undefined;
    case "error":
      return {
        type: "error",
        ename: typeof o.ename === "string" ? o.ename : "",
        evalue: typeof o.evalue === "string" ? o.evalue : "",
        traceback: Array.isArray(o.traceback) ? o.traceback.filter((t): t is string => typeof t === "string") : [],
      };
    default:
      return undefined;
  }
}

/** An `iopub` output message as an item (the same shape nbformat stores); `undefined` for any other message. */
export function itemOfMessage(msg: OutputMessage): OutputItem | undefined {
  const t = msg.header.msg_type;
  if (t === "stream" || t === "execute_result" || t === "display_data" || t === "error")
    return itemOfStored({ ...msg.content, output_type: t });
  return undefined;
}

/** Appends `item`, joining a stream to the stream before it as Jupyter does. */
export function joinItems(items: OutputItem[], item: OutputItem): OutputItem[] {
  const last = items.at(-1);
  if (
    item.type === "stream" &&
    last?.type === "stream" &&
    last.name === item.name &&
    (last.notStored ?? false) === (item.notStored ?? false)
  ) {
    return [...items.slice(0, -1), { ...last, text: last.text + item.text }];
  }
  return [...items, item];
}

/** A `clear_output`: now, or (`wait`) at the next output. */
type Clear = "now" | "wait" | undefined;

function show(out: CellOutput, item: OutputItem | undefined, clear: Clear): CellOutput {
  if (clear === "now") return { ...out, items: [], clearNext: false };
  if (clear === "wait") return { ...out, clearNext: true };
  if (!item) return out;
  const items = out.clearNext ? [] : out.items;
  return { ...out, items: joinItems(items, item), clearNext: false };
}

/** What the page must do after a message: nothing, or read the cell's stored object again. */
export type Effect = "none" | "read";

/**
 * Applies one message of the cell's to what it shows: a message of the shown execution must be
 * its shown number + 1 (one at or below it was already shown and is dropped, one above it leaves a gap: read
 * again); `seq: 0` of a new execution, or a numbered message of a new run, replaces the shown run; a numbered
 * message of a run that lost the object is shown as not stored and kept; the first `stored: false` message of the
 * shown execution is the rest of a run that lost its object: read again once and mark the rest.
 * `table` is the cell's row of the last replay answer, if any.
 */
export function applyMessage(
  out: CellOutput,
  n: Numbering,
  msg: OutputMessage,
  table?: CellTableRow,
): { out: CellOutput; effect: Effect } {
  const t = msg.header.msg_type;
  const clear: Clear = t === "clear_output" ? (msg.content.wait === true ? "wait" : "now") : undefined;
  const item = itemOfMessage(msg);

  if (out.held && n.execution === out.execution)
    return { out: { ...out, held: [...out.held, { n, msg }] }, effect: "none" };

  if (!n.stored) {
    // Never stored, never counted: shown live. The first of the shown execution means it lost its object.
    if (n.execution === out.execution && !out.readFor.includes(n.execution)) {
      const marked = item ? { ...item, notStored: true } : undefined;
      return { out: show({ ...out, readFor: [...out.readFor, n.execution] }, marked, clear), effect: "read" };
    }
    const lostRun = n.execution === out.execution;
    return { out: show(out, item && lostRun ? { ...item, notStored: true } : item, clear), effect: "none" };
  }

  if (n.execution === out.execution) {
    if (n.seq <= out.seq) return { out, effect: "none" };
    if (n.seq === out.seq + 1) return { out: show({ ...out, seq: n.seq }, item, clear), effect: "none" };
    // A gap: the store holds what came between (one read per execution and connection; a later gap waits for the
    // next replay's table, and what it skipped counts as lost).
    if (out.readFor.includes(n.execution)) {
      const lost = out.lost + n.seq - out.seq - 1;
      return { out: show({ ...out, seq: n.seq, lost }, item, clear), effect: "none" };
    }
    return { out: { ...out, readFor: [...out.readFor, n.execution], held: [{ n, msg }] }, effect: "read" };
  }

  // Another execution: a new run's, or one that lost the object.
  const sameKernel = out.kernelNo === n.kernel_no;
  const newRun =
    out.execution === undefined ||
    n.seq === 0 ||
    (sameKernel && out.execNo !== undefined && n.exec_no > out.execNo) ||
    (table !== undefined && table.execution === n.execution && table.acked_seq === null);
  const older = sameKernel && out.execNo !== undefined && n.exec_no < out.execNo;
  if (newRun && !older) {
    const fresh: CellOutput = {
      ...out,
      execution: n.execution,
      kernelNo: n.kernel_no,
      execNo: n.exec_no,
      seq: n.seq,
      fromStart: n.seq === 0,
      items: [],
      // Past its start, the messages before this one were dropped by the cap.
      lost: n.seq > 1 ? n.seq - 1 : 0,
      lostSome: false,
      clearNext: false,
      held: undefined,
      kept: out.kept.filter((k) => k.n.execution !== n.execution),
      sourceHash: undefined,
      tooLarge: false,
    };
    return { out: show(fresh, item, clear), effect: "none" };
  }
  if (!item) return { out, effect: "none" };
  const marked = { ...item, notStored: true };
  return { out: { ...show(out, marked, undefined), kept: [...out.kept, { n, item }] }, effect: "none" };
}

/** Shows the messages held for a read that is over (answered or failed), in their order. */
export function release(out: CellOutput): CellOutput {
  const { held, ...rest } = out;
  if (!held) return out;
  let next: CellOutput = rest;
  for (const h of held) {
    // The execution's one read was this one: a gap that is still there is shown past, and counted as lost.
    if (!next.readFor.includes(h.n.execution)) next = { ...next, readFor: [...next.readFor, h.n.execution] };
    next = applyMessage(next, h.n, h.msg).out;
  }
  return next;
}

/**
 * Applies a read of the cell's stored object (or its absence) after a reconnect or a "read again": the page shows the
 * object, then the kept messages of its execution above its number, then the messages held for the read. An
 * execution the page shows from its start with no acked number in `table` is not put back under an older read.
 */
export function applyRead(out: CellOutput, obj: StoredObject | undefined, table?: CellTableRow): CellOutput {
  const read = readOver(out, obj, table);
  return out.held ? release({ ...read, held: out.held }) : read;
}

function readOver(out: CellOutput, obj: StoredObject | undefined, table?: CellTableRow): CellOutput {
  const shownUnacked =
    out.fromStart &&
    out.execution !== undefined &&
    (table === undefined || table.execution !== out.execution || table.acked_seq === null);
  if (obj === undefined) {
    // Cleared, or nothing stored yet: what the page shows from a start stays.
    return shownUnacked ? out : { ...emptyOutput(), readFor: out.readFor };
  }
  if (obj.execution !== out.execution && shownUnacked) return out;
  const marks = { sourceHash: obj.source_hash, tooLarge: obj.too_large === true, lostSome: obj.lost === true };
  if (obj.execution === out.execution && obj.seq <= out.seq && !out.items.some((i) => i.notStored)) {
    // Nothing new to show; the object's marks still count (the cap is known only once the relay stores).
    return out.sourceHash === marks.sourceHash &&
      (out.tooLarge ?? false) === marks.tooLarge &&
      (out.lostSome ?? false) === marks.lostSome
      ? out
      : { ...out, ...marks };
  }

  let items: OutputItem[] = [];
  for (const o of obj.outputs) {
    const item = itemOfStored(o);
    if (item) items = joinItems(items, item);
  }
  let seq = obj.seq;
  // The earlier shown run's lines stay, marked; the kept lines of the object's run above its number follow it.
  const earlier = obj.execution !== out.execution ? out.items.filter((i) => i.notStored) : [];
  const after = out.kept
    .filter((k) => k.n.execution === obj.execution && k.n.seq > obj.seq)
    .sort((a, b) => a.n.seq - b.n.seq);
  for (const k of after) {
    if (k.n.seq !== seq + 1) break;
    items = joinItems(items, k.item);
    seq = k.n.seq;
  }
  return {
    ...out,
    execution: obj.execution,
    kernelNo: obj.kernel_no,
    execNo: obj.exec_no,
    seq,
    fromStart: false,
    items: [...earlier, ...items],
    // The object says only that some were dropped: a count from this connection's replay stays.
    lost: marks.lostSome && obj.execution === out.execution ? out.lost : 0,
    clearNext: false,
    kept: out.kept.filter((k) => k.n.execution !== obj.execution),
    ...marks,
  };
}

/** After a replay answer: whether the cell's stored object must be read again (its execution or acked number moved). */
export function needsRead(out: CellOutput, row: CellTableRow | undefined): boolean {
  if (!row) return false;
  if (row.execution !== out.execution) return !(out.fromStart && row.acked_seq === null);
  return row.acked_seq !== null && row.acked_seq > out.seq;
}

/** Jupyter's tracebacks carry ANSI colours; the page shows plain text. */
export function plainTraceback(lines: readonly string[]): string {
  // eslint-disable-next-line no-control-regex
  return lines.join("\n").replace(/\u001b\[[0-9;]*[A-Za-z]/g, "");
}
