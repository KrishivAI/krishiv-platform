// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The runs of what is not saved yet. A dashboard's own run reads its saved document, so a panel whose query is new or
// changed is run by itself, as a statement of the person who edits, when it only reads and they ask for it. Each is
// kept by its source and compute: an undo or a second panel of the same query finds its rows again.
import { ApiError } from "#lib/api/client.ts";
import { runStatement } from "#lib/sql/queries.ts";
import { namesIn, type Bound } from "./bind.ts";
import type { PanelRun, Source } from "./document.ts";
import { onlyReads } from "./reads.ts";

export type Draft =
  | { state: "starting" }
  /** It reads a name that nothing here gives a value. */
  | { state: "parameters" }
  /** It may write: it is not sent. */
  | { state: "writes" }
  | { state: "ran"; run: Omit<PanelRun, "panel"> };

const keyOf = (source: Source, compute: string) => JSON.stringify([source, compute]);

export class Drafts {
  /** A plain record: svelte/reactivity would land in the file that every page loads. */
  #held = $state.raw<Record<string, Draft>>({});
  #ws: string;
  /** Reads a saved query with its values; null when one of its parameters has none. */
  #read: (name: string) => Promise<Bound | null>;

  constructor(ws: string, read: (name: string) => Promise<Bound | null>) {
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
      const query = source.type === "sql" ? { text: source.sql, parameters: {} } : await this.#read(source.name);
      if (!query || [...namesIn(query.text)].some((name) => !Object.hasOwn(query.parameters, name))) {
        this.#keep(key, { state: "parameters" });
        return;
      }
      if (!onlyReads(query.text)) {
        this.#keep(key, { state: "writes" });
        return;
      }
      const statement = await runStatement(this.#ws, query.text, compute, { parameters: query.parameters });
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
