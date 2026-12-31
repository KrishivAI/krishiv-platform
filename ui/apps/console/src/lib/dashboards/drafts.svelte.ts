// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The runs of what is not saved yet. A dashboard's own run reads its saved document, so a panel whose query is new or
// changed is run by itself, as a statement of the person who edits, when it only reads and they ask for it. Each is
// kept by its source and compute: an undo or a second panel of the same query finds its rows again.
import { ApiError } from "#lib/api/client.ts";
import { runStatement } from "#lib/sql/queries.ts";
import type { PanelRun, Source } from "./document.ts";
import { readsParameters } from "./edit.ts";
import { onlyReads } from "./reads.ts";

export type Draft =
  | { state: "starting" }
  /** It reads a filter or the time range by name: a statement takes no values yet, so only a saved panel can run. */
  | { state: "parameters" }
  /** It may write: it is not sent. */
  | { state: "writes" }
  | { state: "ran"; run: Omit<PanelRun, "panel"> };

const keyOf = (source: Source, compute: string) => JSON.stringify([source, compute]);

export class Drafts {
  /** A plain record: svelte/reactivity would land in the file that every page loads. */
  #held = $state.raw<Record<string, Draft>>({});
  #ws: string;
  /** Reads a saved query's text; null when one of its parameters has no value. */
  #read: (name: string) => Promise<string | null>;

  constructor(ws: string, read: (name: string) => Promise<string | null>) {
    this.#ws = ws;
    this.#read = read;
  }

  #keep(key: string, draft: Draft): void {
    this.#held = { ...this.#held, [key]: draft };
  }

  of(source: Source, compute: string): Draft | undefined {
    return this.#held[keyOf(source, compute)];
  }

  async start(source: Source, compute: string): Promise<void> {
    if (source.type !== "saved_query" && source.type !== "sql") return;
    const key = keyOf(source, compute);
    if (this.#held[key]?.state === "starting") return;
    this.#keep(key, { state: "starting" });
    try {
      const sql = source.type === "sql" ? source.sql : await this.#read(source.name);
      if (sql === null || readsParameters(sql)) {
        this.#keep(key, { state: "parameters" });
        return;
      }
      if (!onlyReads(sql)) {
        this.#keep(key, { state: "writes" });
        return;
      }
      const statement = await runStatement(this.#ws, sql, compute);
      this.#keep(key, { state: "ran", run: { statement_id: statement.id } });
    } catch (e) {
      const known = e instanceof ApiError;
      this.#keep(key, {
        state: "ran",
        run: { error_class: known ? e.code : "ERROR", error_message: e instanceof Error ? e.message : String(e) },
      });
    }
  }
}
