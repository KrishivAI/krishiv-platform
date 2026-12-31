// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { QueryRecord } from "#lib/queries/model.ts";
import { changesSoon, typedQueries } from "./last.ts";

const row = (over: Partial<QueryRecord>): QueryRecord =>
  ({
    id: `c/s/${over.query_id ?? "q"}`,
    query_id: "q",
    phase: "history",
    state: "finished",
    source: "sql_editor",
    statement_text: "SELECT 1",
    ...over,
  }) as QueryRecord;

describe("typedQueries", () => {
  it("has nothing to offer without a query from an editor", () => {
    expect(typedQueries([])).toEqual([]);
    expect(typedQueries([row({ source: "job_run" }), row({ source: "agent" }), row({ source: "notebook" })])).toEqual(
      [],
    );
  });

  it("puts the newest first by the time it was sent, whatever the list's order", () => {
    const old = row({ query_id: "old", phase: "live", state: "running", submitted_at: "2026-12-24T09:00:00Z" });
    const last = row({ query_id: "new", submitted_at: "2026-12-24T10:00:00Z" });
    expect(typedQueries([old, last]).map((q) => q.query_id)).toEqual(["new", "old"]);
    expect(typedQueries([last, old]).map((q) => q.query_id)).toEqual(["new", "old"]);
  });

  it("knows a live console query by its statement", () => {
    const live = { phase: "live", state: "running", source: "other", submitted_at: "2026-12-24T10:00:00Z" } as const;
    expect(typedQueries([row(live)])).toEqual([]);
    expect(typedQueries([row({ ...live, query_id: "mine", statement_id: "stmt_1" })])).toHaveLength(1);
  });

  it("leaves out an ended query of an unnamed client, and one without its text", () => {
    expect(typedQueries([row({ source: "other", statement_id: "stmt_1" }), row({ statement_text: null })])).toEqual([]);
  });

  it("has a query that is in the list as live and as ended once, as ended", () => {
    const live = row({ phase: "live", state: "running", source: "other", statement_id: "stmt_1" });
    for (const items of [
      [live, row({})],
      [row({}), live],
    ])
      expect(typedQueries(items).map((q) => q.phase)).toEqual(["history"]);
  });
});

describe("changesSoon", () => {
  const now = Date.parse("2026-12-24T10:00:00Z");
  const ended = (over: Partial<QueryRecord>) =>
    row({ ended_at: "2026-12-24T09:59:50Z", statement_text: null, ...over });
  it("is so while a query runs, and while one that just ended has no text", () => {
    expect(changesSoon([row({ phase: "live", state: "running" })], now)).toBe(true);
    expect(changesSoon([ended({})], now)).toBe(true);
  });
  it("is not so for a text that is there, is hidden, never came, or is not the person's", () => {
    const never = ended({ ended_at: "2026-12-24T09:00:00Z" });
    const rows = [ended({ statement_text: "SELECT 1" }), ended({ statement_hidden: true }), never];
    expect(changesSoon([...rows, ended({ source: "job_run" })], now)).toBe(false);
  });
});
