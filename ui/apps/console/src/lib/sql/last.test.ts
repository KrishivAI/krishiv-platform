// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { QueryRecord } from "#lib/queries/model.ts";
import { typedQueries } from "./last.ts";

const row = (over: Partial<QueryRecord>): QueryRecord =>
  ({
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
});
