// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The runs of what is not saved yet. A dashboard's own run reads its saved document, so a panel whose query is new or
// changed is run by itself, as a statement of the person who edits that the server lets only read, when they ask for it.
// Each is kept by its source, its compute and, for a saved query, the values it was given: an undo or a second panel of
// the same query finds its rows again, and another period or default does not show the old ones.
import { ApiError } from "#lib/api/client.ts";
import { runStatement } from "#lib/sql/queries.ts";
import { namesIn, type Bound } from "./bind.ts";
import type { Dashboard, PanelRun, Source } from "./document.ts";
import { valuesOf } from "./ran.ts";

/** `version`: the saved query's, as it was run; an SQL text has none, nor has a query that could not be read. */
export type Draft =
  | { state: "starting" }
  /** It reads a name that nothing here gives a value. */
  | { state: "parameters"; version?: number | undefined }
  | { state: "ran"; run: Omit<PanelRun, "panel">; version?: number | undefined };

/** A saved query as it is stored now: its version, and its text with its values; null when a parameter has none. */
export type Read = { version: number; bound: Bound | null };

export class Drafts {
  /** A plain record: svelte/reactivity would land in the file that every page loads. */
  #held = $state.raw<Record<string, Draft>>({});
  /** What the person asked to run, whatever compute and values it was run with. */
  #asked: Record<string, true> = {};
  #ws: string;
  #read: (name: string, d: Dashboard) => Promise<Read>;
  #values: (d: Dashboard) => string;

  constructor(
    ws: string,
    read: (name: string, d: Dashboard) => Promise<Read>,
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

  /** Whether the person ran this query here: another compute or other values may then run it again. */
  asked(source: Source): boolean {
    return Object.hasOwn(this.#asked, JSON.stringify(source));
  }

  async start(source: Source, compute: string, d: Dashboard): Promise<void> {
    if (source.type !== "saved_query" && source.type !== "sql") return;
    const key = this.#keyOf(source, compute, d);
    if (this.#held[key]?.state === "starting") return;
    this.#asked[JSON.stringify(source)] = true;
    this.#keep(key, { state: "starting" });
    let version: number | undefined;
    try {
      let query: Bound | null = source.type === "sql" ? { text: source.sql, parameters: {} } : null;
      if (source.type === "saved_query") ({ version, bound: query } = await this.#read(source.name, d));
      if (!query || [...namesIn(query.text)].some((name) => !Object.hasOwn(query.parameters, name))) {
        this.#keep(key, { state: "parameters", version });
        return;
      }
      const { text, parameters } = query;
      const statement = await runStatement(this.#ws, text, compute, { parameters, readOnly: true });
      this.#keep(key, { state: "ran", version, run: { statement_id: statement.id } });
    } catch (e) {
      const known = e instanceof ApiError;
      this.#keep(key, {
        state: "ran",
        version,
        run: { error_class: known ? e.code : "ERROR", error_message: e instanceof Error ? e.message : String(e) },
      });
    }
  }
}
