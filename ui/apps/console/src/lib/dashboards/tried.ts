// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A new chart's query, run once as whoever opens the dashboard runs it: its preview ran with the period and the values
// chosen on the page, and may end well only with those. No panel shows these rows, so only how the run ends counts.
import { api, ApiError, body } from "#lib/api/client.ts";
import { runStatement } from "#lib/sql/queries.ts";
import { isTerminal } from "#lib/sql/statement.ts";
import type { Bound } from "./bind.ts";

/** How often a run is looked at, 250 ms apart, before the person is told that it still runs. */
const LOOKS = 20;

/** `null`: it ended well. `runs`: it has not ended yet. `error`: why it failed, in the server's words. */
export type Ended = null | { runs: true } | { error: string };

export class Tried {
  #ws: string;
  /** The statement of each run, by its key; `null` once it ended well. */
  #runs = new Map<string, Promise<string> | null>();

  constructor(ws: string) {
    this.#ws = ws;
  }

  /** `key`: the query as it is stored, its compute and its values. A run that failed is not kept: the next try runs it. */
  async run(key: string, query: Bound, compute: string): Promise<Ended> {
    let run = this.#runs.get(key);
    if (run === null) return null;
    if (run === undefined) {
      const { text, parameters } = query;
      run = runStatement(this.#ws, text, compute, { parameters, readOnly: true }).then((s) => s.id);
      // Two charts of one query share its run.
      this.#runs.set(key, run);
    }
    try {
      const statement = await run;
      for (let look = 0; look < LOOKS; look += 1) {
        if (look > 0) await new Promise((done) => setTimeout(done, 250));
        const path = { ws: this.#ws, statement };
        const { state, error } = body(await api.GET("/api/v1/w/{ws}/statements/{statement}", { params: { path } }));
        if (!isTerminal(state)) continue;
        if (state === "succeeded") {
          this.#runs.set(key, null);
          return null;
        }
        this.#runs.delete(key);
        return { error: error?.message ?? state };
      }
      return { runs: true };
    } catch (e) {
      this.#runs.delete(key);
      if (e instanceof ApiError) return { error: e.message };
      throw e;
    }
  }
}
