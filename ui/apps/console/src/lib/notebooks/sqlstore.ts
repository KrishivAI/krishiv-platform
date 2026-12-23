// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the page stores of its SQL cells' runs, on the relay beside the Python cells' outputs. A run is written twice:
// when it starts (`running`, no outputs) over the version the page knows, and when it ended, over the version that
// first write returned, so the end of one run never replaces another run's result. A result that could not be stored
// is still shown, and the page says so.
import { ApiError } from "#lib/api/client.ts";
import {
  isKernelCell,
  isNamed,
  OUTPUT_CHANGED,
  OUTPUT_TOO_LARGE,
  type SqlOutputWrite,
  type StoredCell,
} from "./calls.ts";
import { tableOf, type Rendering } from "./render.ts";
import { SHOWN_ROWS, type SqlRun } from "./sqlcell.ts";
import { isTerminal } from "#lib/sql/statement.ts";

export type SqlStoreIo = {
  read(cell: string): Promise<StoredCell | undefined>;
  write(cell: string, output: SqlOutputWrite, version: string | undefined): Promise<string>;
};

/** Why a shown result is not the stored one: the write failed, or another run of the cell is stored. */
export type StoreNote = "not-stored" | "another-run";

/** One run's place in the store: `end` writes its result, and answers what the page has to say about it. */
export type StoredRun = { end(outputs: unknown[]): Promise<StoreNote | undefined> };

export class SqlStore {
  #io: SqlStoreIo;
  #versions = new Map<string, string>();
  /** Each cell's last write: the next one waits for it. */
  #tail = new Map<string, Promise<unknown>>();

  constructor(io: SqlStoreIo) {
    this.#io = io;
  }

  /** The versions a read of the stored outputs saw; a cell with a write on its way keeps what that answers. */
  saw(cells: StoredCell[]): void {
    for (const c of cells) if (!this.#tail.has(c.cell_id)) this.#versions.set(c.cell_id, c.object_version);
  }

  /** The cells' stored outputs were cleared: the next run writes a new object. */
  forget(cells: string[]): void {
    for (const c of cells) this.#versions.delete(c);
  }

  /** Answers when the cells' writes asked for so far have ended, well or not. */
  async settled(cells: string[]): Promise<void> {
    await Promise.allSettled(cells.map((c) => this.#tail.get(c)));
  }

  /** A run started: stores it as `running`, after the cell's earlier writes. */
  begin(cell: string, execution: string, source_hash: string): StoredRun {
    const running: SqlOutputWrite = { execution, source_hash, state: "running", outputs: [] };
    const started = this.#after(cell, async () => {
      try {
        return await this.#write(cell, running, this.#versions.get(cell));
      } catch (e) {
        if (!isNamed(e, OUTPUT_CHANGED)) throw e;
        // Another tab or a Python run of the cell wrote since: this run is the newest, so it goes over that one, once.
        const now = await this.#io.read(cell);
        return this.#write(cell, running, now?.object_version);
      }
    });
    return this.#run(cell, { execution, source_hash }, started);
  }

  /** A run stored as `running` by an earlier visit: its end goes over the object read. */
  resume(c: StoredCell): StoredRun {
    return this.#run(
      c.cell_id,
      { execution: c.execution, source_hash: c.source_hash ?? "" },
      Promise.resolve(c.object_version),
    );
  }

  #run(cell: string, of: { execution: string; source_hash: string }, started: Promise<string>): StoredRun {
    // Told by `end`; a run the page stopped reading never asks.
    started.catch(() => {});
    return {
      end: (outputs) =>
        this.#after(cell, async () => {
          const done: SqlOutputWrite = { ...of, state: "done", outputs };
          try {
            const version = await started;
            try {
              await this.#write(cell, done, version);
            } catch (e) {
              if (!isNamed(e, OUTPUT_TOO_LARGE)) throw e;
              await this.#write(cell, { ...done, outputs: [], too_large: true }, version);
            }
            return undefined;
          } catch (e) {
            return isNamed(e, OUTPUT_CHANGED) ? this.#changed(cell, of.execution) : "not-stored";
          }
        }),
    };
  }

  /** The end write's condition failed: this run may be stored all the same (another tab of the person followed it). */
  async #changed(cell: string, execution: string): Promise<StoreNote | undefined> {
    try {
      const now = await this.#io.read(cell);
      if (!now) return "not-stored";
      this.#versions.set(cell, now.object_version);
      if (now.execution !== execution) return "another-run";
      return now.state === "done" ? undefined : "not-stored";
    } catch {
      return "not-stored";
    }
  }

  async #write(cell: string, output: SqlOutputWrite, version: string | undefined): Promise<string> {
    const next = await this.#io.write(cell, output, version);
    this.#versions.set(cell, next);
    return next;
  }

  #after<T>(cell: string, fn: () => Promise<T>): Promise<T> {
    const p = (this.#tail.get(cell) ?? Promise.resolve()).then(fn, fn);
    this.#tail.set(cell, p);
    const clear = () => {
      if (this.#tail.get(cell) === p) this.#tail.delete(cell);
    };
    p.then(clear, clear);
    return p;
  }
}

const TABLE = "application/vnd.dataresource+json";
/** The stored name of a run that was cancelled; the page shows its own word for it. */
export const CANCELLED = "KRISHIV_STATEMENT_CANCELLED";

/** A value as stored: nested values as JSON text, so the stored table reads as the live one. */
const plain = (v: unknown): unknown => (typeof v === "object" && v !== null ? JSON.stringify(v) : (v ?? null));

/**
 * The stored form of an ended run: its rows as a table (the first 1,000, with the total where it is known), its error,
 * or nothing for a command. `undefined` while the end is not known: the run goes on, or a call for it failed.
 */
export function outputsOf(run: SqlRun): unknown[] | undefined {
  const s = run.statement;
  if (!s || !isTerminal(s.state)) return undefined;
  if (s.state === "cancelled") return [{ output_type: "error", ename: CANCELLED, evalue: "", traceback: [] }];
  if (s.state !== "succeeded") {
    const e = s.error;
    return [{ output_type: "error", ename: e?.class ?? e?.code ?? "", evalue: e?.message ?? "", traceback: [] }];
  }
  if (s.statement_kind === "command") return [];
  if (!run.page) return undefined;
  const { columns, rows } = run.page;
  const total = totalOf(run);
  return [
    {
      output_type: "display_data",
      data: {
        [TABLE]: {
          schema: { fields: columns.map((c) => ({ name: c.name, type: c.type })) },
          data: rows.slice(0, SHOWN_ROWS).map((r) => r.map(plain)),
        },
      },
      metadata: total === undefined ? {} : { krishiv: { total_rows: total } },
    },
  ];
}

/** The result's row count where it is known: the engine's, or the page's own when it is the whole result. */
export function totalOf(run: SqlRun): number | undefined {
  const read = run.page?.rows.length ?? 0;
  const said = run.statement?.row_count;
  if (said !== undefined) return Math.max(said, read);
  return run.page && !run.page.next_page_token ? read : undefined;
}

/** A failed follow that says the result is gone (not a server that did not answer). */
export const isNotKept = (e: unknown): boolean =>
  e instanceof ApiError && e.status >= 400 && e.status < 500 && e.status !== 429;

/** A stored SQL result as the page draws it. */
export type StoredSql = {
  table?: Extract<Rendering, { kind: "table" }>;
  /** More rows than shown, and how many is not known. */
  partial: boolean;
  error?: { name: string; message: string };
  cancelled: boolean;
  tooLarge: boolean;
};

export const isSqlCell = (c: StoredCell): boolean => !isKernelCell(c) && c.state !== undefined;

/** Reads a stored SQL cell's output; what it does not know is left out, never run or drawn as anything but text. */
export function storedSql(c: StoredCell): StoredSql {
  const r: StoredSql = { partial: false, cancelled: false, tooLarge: c.too_large === true };
  for (const o of c.outputs as Record<string, unknown>[]) {
    if (o.output_type === "error") {
      if (o.ename === CANCELLED) r.cancelled = true;
      else r.error = { name: String(o.ename ?? ""), message: String(o.evalue ?? "") };
    } else if (typeof o.data === "object" && o.data !== null) {
      const table = tableOf((o.data as Record<string, unknown>)[TABLE], o.metadata);
      if (!table) continue;
      r.table = table;
      const k = (o.metadata as { krishiv?: { total_rows?: unknown } } | undefined)?.krishiv;
      r.partial = typeof k?.total_rows !== "number";
    }
  }
  return r;
}
