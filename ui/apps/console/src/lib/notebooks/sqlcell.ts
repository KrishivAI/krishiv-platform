// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// A SQL cell's run: the statement API of the SQL editor. Each cell is its own statement, sent as written with the
// notebook's session: the catalog and schema of a `USE` reach the next cell, `SET` and temporary views do not
// (`endsWithCell`). The run asks for no wait, the state is read until it stops, then the first page of rows.
// `followStatement` reads a run that another visit started.
import { api, body } from "#lib/api/client.ts";
import type { components } from "#lib/api/schema.gen.ts";
import { isTerminal } from "#lib/sql/statement.ts";

export type Statement = components["schemas"]["Statement"];
export type ResultPage = components["schemas"]["ResultPage"];

/** Read the state this often while the statement runs. */
export const POLL_MS = 1_000;

/** A cell's run as the page shows it: `statement` once submitted, `page` once succeeded with rows, `error` when a call failed. */
export type SqlRun = { statement?: Statement; page?: ResultPage; error?: unknown };

export type SqlIo = {
  /** `session`: the notebook session on `compute` whose cells share what `USE` sets; without it the cell stands alone. */
  run(text: string, compute: string, session?: string): Promise<Statement>;
  get(id: string): Promise<Statement>;
  result(id: string): Promise<ResultPage>;
  sleep(ms: number): Promise<void>;
};

export function sqlIo(ws: string): SqlIo {
  return {
    run: async (text, compute, session) =>
      body(
        await api.POST("/api/v1/w/{ws}/statements", {
          params: { path: { ws } },
          body: { text, compute, wait_timeout: 0, ...(session && { notebook_session_id: session }) },
        }),
      ),
    get: async (statement) =>
      body(await api.GET("/api/v1/w/{ws}/statements/{statement}", { params: { path: { ws, statement } } })),
    result: async (statement) =>
      body(
        await api.GET("/api/v1/w/{ws}/statements/{statement}/result", {
          params: { path: { ws, statement }, query: {} },
          headers: { Accept: "application/json" },
        }),
      ) as ResultPage,
    sleep: (ms) => new Promise((r) => setTimeout(r, ms)),
  };
}

/**
 * Runs `text` and reports each step through `update`. `stopped()` ends the reading (the page went, or the cell ran
 * again); the statement itself is not cancelled here.
 */
export function runSqlCell(
  io: SqlIo,
  req: { text: string; compute: string; session?: string | undefined },
  update: (r: SqlRun) => void,
  stopped: () => boolean = () => false,
): Promise<SqlRun> {
  return follow(io, () => io.run(req.text, req.compute, req.session), update, stopped);
}

/** Reads a statement that was sent before, to its end and its rows, as `runSqlCell` does for its own. */
export function followStatement(
  io: SqlIo,
  id: string,
  update: (r: SqlRun) => void,
  stopped: () => boolean = () => false,
): Promise<SqlRun> {
  return follow(io, () => io.get(id), update, stopped);
}

async function follow(
  io: SqlIo,
  first: () => Promise<Statement>,
  update: (r: SqlRun) => void,
  stopped: () => boolean,
): Promise<SqlRun> {
  let run: SqlRun = {};
  const set = (r: SqlRun) => {
    run = r;
    if (!stopped()) update(r);
  };
  try {
    let s = await first();
    set({ statement: s });
    while (!isTerminal(s.state)) {
      await io.sleep(POLL_MS);
      if (stopped()) return run;
      s = await io.get(s.id);
      set({ statement: s });
    }
    if (s.state === "succeeded" && s.statement_kind !== "command") set({ statement: s, page: await io.result(s.id) });
  } catch (error) {
    set({ ...run, error });
  }
  return run;
}

const LEADING_COMMENT = /^(?:\s+|--[^\n]*(?:\n|$)|\/\*[\s\S]*?\*\/)/;
const USE = /^USE\b/i;
const CELL_STATE = /^(?:SET|RESET)\b|^CREATE\s+(?:OR\s+REPLACE\s+)?(?:GLOBAL\s+)?TEMP(?:ORARY)?\s+(?:VIEW|FUNCTION)\b/i;

function withoutComments(source: string): string {
  let s = source;
  for (let m = LEADING_COMMENT.exec(s); m && m[0] !== ""; m = LEADING_COMMENT.exec(s)) s = s.slice(m[0].length);
  return s;
}

/** The cell's text sets something that ends with its own statement (`SET`, a temporary view): the page says so. */
export function endsWithCell(source: string): boolean {
  return CELL_STATE.test(withoutComments(source));
}

/** The cell's text is a `USE`: it lasts for the next cells of the same session. */
export function isUse(source: string): boolean {
  return USE.test(withoutComments(source));
}

/** The statement was refused, and not run, because the session it was to run in is gone: a new one has no `USE`. */
export function lostSession(r: SqlRun): boolean {
  return r.statement?.state === "failed" && (r.statement.error?.class.startsWith("INVALID_HANDLE.SESSION_") ?? false);
}

/** The rows a cell shows (past 1,000 rows, "showing 1,000 of N"). */
export const SHOWN_ROWS = 1_000;
