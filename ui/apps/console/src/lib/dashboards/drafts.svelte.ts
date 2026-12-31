// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The runs of what is not saved yet. A dashboard's own run reads its saved document, so a panel whose query is new or
// changed is run by itself, as a statement of the person who edits, when it only reads and they ask for it. Each is
// kept by its source, its compute and, for a saved query, the values it was given: an undo or a second panel of the same
// query finds its rows again, and another period or default does not show the old ones.
import { ApiError } from "#lib/api/client.ts";
import { runStatement } from "#lib/sql/queries.ts";
import { namesIn, type Bound } from "./bind.ts";
import type { Dashboard, PanelRun, Source } from "./document.ts";
import { valuesOf } from "./ran.ts";
import { onlyReads } from "./reads.ts";

export type Draft =
  | { state: "starting" }
  /** It reads a name that nothing here gives a value. */
  | { state: "parameters" }
  /** It may write: it is not sent. */
  | { state: "writes" }
  | { state: "ran"; run: Omit<PanelRun, "panel"> };

export class Drafts {
  /** A plain record: svelte/reactivity would land in the file that every page loads. */
  #held = $state.raw<Record<string, Draft>>({});
  #ws: string;
  /** Reads a saved query with its values; null when one of its parameters has none. */
  #read: (name: string, d: Dashboard) => Promise<Bound | null>;
  #values: (d: Dashboard) => string;

  constructor(
    ws: string,
    read: (name: string, d: Dashboard) => Promise<Bound | null>,
    values: (d: Dashboard) => string = valuesOf,
  ) {
    this.#ws = ws;
    this.#read = read;
    this.#values = values;
  }

  /** An SQL text is run without values. */
  #keyOf(source: Source, compute: string, d: Dashboard): string {
    return JSON.stringify([source, compute, source.type === "saved_query" ? this.#values(d) : ""]);
  }

  #keep(key: string, draft: Draft): void {
    this.#held = { ...this.#held, [key]: draft };
  }

  of(source: Source, compute: string, d: Dashboard): Draft | undefined {
    return this.#held[this.#keyOf(source, compute, d)];
  }

  async start(source: Source, compute: string, d: Dashboard): Promise<void> {
    if (source.type !== "saved_query" && source.type !== "sql") return;
    const key = this.#keyOf(source, compute, d);
    if (this.#held[key]?.state === "starting") return;
    this.#keep(key, { state: "starting" });
    try {
      const query = source.type === "sql" ? { text: source.sql, parameters: {} } : await this.#read(source.name, d);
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
