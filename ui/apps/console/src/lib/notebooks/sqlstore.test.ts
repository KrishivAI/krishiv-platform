// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { OUTPUT_CHANGED, OUTPUT_TOO_LARGE, type SqlOutputWrite, type StoredCell } from "./calls.ts";
import type { SqlRun } from "./sqlcell.ts";
import { CANCELLED, isNotKept, outputsOf, SqlStore, storedSql, totalOf } from "./sqlstore.ts";

const named = (status: number, name: string) =>
  new ApiError(status, { code: "conflict", class: name, message: "refused" } as never);

/** The relay's store of one cell: a write needs the version of the object it goes over. */
function relay(first?: { execution: string; version: string }) {
  let no = 0;
  const r = {
    object: first && ({ cell_id: "c", state: "done", outputs: [], execution: first.execution } as Partial<StoredCell>),
    version: first?.version,
    writes: [] as SqlOutputWrite[],
    fail: [] as (unknown | undefined)[],
    io: {
      read: async () => r.object && ({ ...r.object, object_version: r.version } as StoredCell),
      write: async (_cell: string, output: SqlOutputWrite, version: string | undefined) => {
        const f = r.fail.shift();
        if (f !== undefined) throw f;
        if (version !== r.version) throw named(409, OUTPUT_CHANGED);
        r.writes.push(output);
        r.object = { cell_id: "c", ...output } as Partial<StoredCell>;
        return (r.version = `w${++no}`);
      },
    },
  };
  return r;
}
const states = (r: ReturnType<typeof relay>) => r.writes.map((w) => `${w.execution} ${w.state}`);

describe("SqlStore", () => {
  it("stores a run when it starts and when it ends", async () => {
    const r = relay();
    expect(await new SqlStore(r.io).begin("c", "s1", "h").end(["x"])).toBeUndefined();
    expect(r.writes).toEqual([
      { execution: "s1", source_hash: "h", state: "running", outputs: [] },
      { execution: "s1", source_hash: "h", state: "done", outputs: ["x"] },
    ]);
  });

  it("says when the writes asked for so far have ended", async () => {
    const r = relay();
    const store = new SqlStore(r.io);
    void store.begin("c", "s1", "h");
    expect(r.writes).toEqual([]);
    await store.settled(["c", "another"]);
    expect(states(r)).toEqual(["s1 running"]);
  });

  it("goes over the object read at the open, and over one it did not know, once", async () => {
    const r = relay({ execution: "old", version: "o1" });
    const known = new SqlStore(r.io);
    known.saw([{ cell_id: "c", object_version: "o1" } as StoredCell]);
    expect(await known.begin("c", "s1", "h").end([])).toBeUndefined();
    expect(await new SqlStore(r.io).begin("c", "s2", "h").end([])).toBeUndefined();
    expect(states(r)).toEqual(["s1 running", "s1 done", "s2 running", "s2 done"]);
  });

  it("a new run waits for the earlier one's write, and an old run's end never replaces it", async () => {
    const r = relay();
    const store = new SqlStore(r.io);
    const a = store.begin("c", "s1", "h");
    const b = store.begin("c", "s2", "h");
    expect(await Promise.all([a.end(["old"]), b.end(["new"])])).toEqual(["another-run", undefined]);
    expect(r.object).toMatchObject({ execution: "s2", outputs: ["new"] });
  });

  it("a run another tab stored to its end needs no note", async () => {
    const r = relay();
    const run = new SqlStore(r.io).begin("c", "s1", "h");
    await Promise.resolve();
    await new Promise((done) => setTimeout(done));
    r.version = "other";
    r.object = { ...r.object, state: "done" };
    expect(await run.end([])).toBeUndefined();
  });

  it("stores a result past the limit as too large, and says when nothing could be stored", async () => {
    const r = relay();
    r.fail = [undefined, named(413, OUTPUT_TOO_LARGE)];
    expect(await new SqlStore(r.io).begin("c", "s1", "h").end(["big"])).toBeUndefined();
    expect(r.writes[1]).toMatchObject({ state: "done", outputs: [], too_large: true });

    const down = relay();
    down.fail = [new Error("offline")];
    expect(await new SqlStore(down.io).begin("c", "s1", "h").end([])).toBe("not-stored");
    expect(down.writes).toEqual([]);
  });

  it("ends a run an earlier visit stored as running; a cleared cell starts a new object", async () => {
    const r = relay({ execution: "s1", version: "o1" });
    const store = new SqlStore(r.io);
    const c = { cell_id: "c", execution: "s1", source_hash: "h", object_version: "o1" } as StoredCell;
    store.saw([c]);
    expect(await store.resume(c).end(["x"])).toBeUndefined();
    expect(states(r)).toEqual(["s1 done"]);
    r.version = r.object = undefined;
    store.forget(["c"]);
    expect(await store.begin("c", "s2", "h").end([])).toBeUndefined();
  });
});

const run = (statement: object, page?: object) =>
  ({ statement: { id: "s1", ...statement }, page }) as unknown as SqlRun;
const cell = (outputs: unknown[], more: object = {}) =>
  ({ cell_id: "c", state: "done", execution: "s1", object_version: "o", outputs, ...more }) as StoredCell;

describe("outputsOf and storedSql", () => {
  const columns = [{ name: "a", type: "BIGINT" }];

  it("a stored table reads back as the live one", () => {
    const r = run(
      { state: "succeeded", statement_kind: "query", row_count: 5 },
      { columns, rows: [["9007199254740993"], [null], [{ x: 1 }]], next_page_token: "n" },
    );
    const s = storedSql(cell(outputsOf(r)!));
    expect(s.table).toMatchObject({ columns: ["a"], rows: [["9007199254740993"], [null], ['{"x":1}']], total: 5 });
    expect(s.partial).toBe(false);
  });

  it("the total is left out while it is not known, and at most 1,000 rows are stored", () => {
    const rows = Array.from({ length: 1200 }, (_, i) => [i]);
    const r = run({ state: "succeeded", statement_kind: "query" }, { columns, rows, next_page_token: "n" });
    expect(totalOf(r)).toBeUndefined();
    const s = storedSql(cell(outputsOf(r)!));
    expect(s.table?.rows).toHaveLength(1000);
    expect(s.partial).toBe(true);
    expect(totalOf(run({ state: "succeeded" }, { columns, rows: [] }))).toBe(0);
  });

  it("a failure, a cancel and a command have their own forms", () => {
    const failed = run({ state: "failed", error: { code: "invalid", class: "PARSE_SYNTAX_ERROR", message: "near x" } });
    expect(storedSql(cell(outputsOf(failed)!)).error).toEqual({ name: "PARSE_SYNTAX_ERROR", message: "near x" });
    const cancelled = outputsOf(run({ state: "cancelled" }))!;
    expect(cancelled).toMatchObject([{ ename: CANCELLED, traceback: [] }]);
    expect(storedSql(cell(cancelled))).toEqual({ partial: false, cancelled: true, tooLarge: false });
    expect(outputsOf(run({ state: "succeeded", statement_kind: "command" }))).toEqual([]);
  });

  it("an end that is not known is not stored", () => {
    expect(outputsOf(run({ state: "running" }))).toBeUndefined();
    expect(outputsOf(run({ state: "succeeded", statement_kind: "query" }))).toBeUndefined();
    expect(outputsOf({} as SqlRun)).toBeUndefined();
  });

  it("a stored output of another kind is left out, never drawn", () => {
    const html = cell([{ output_type: "display_data", data: { "text/html": "<script>" }, metadata: {} }], {
      too_large: true,
    });
    expect(storedSql(html)).toEqual({ partial: false, cancelled: false, tooLarge: true });
  });

  it("tells a result that is gone from a server that did not answer", () => {
    expect(isNotKept(named(404, "X"))).toBe(true);
    expect(isNotKept(named(429, "X"))).toBe(false);
    expect(isNotKept(named(503, "X"))).toBe(false);
    expect(isNotKept(new Error("offline"))).toBe(false);
  });
});
