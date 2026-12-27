// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { QueryRecord } from "#lib/queries/model.ts";
import { lastOf } from "./last.ts";

const row = (over: Partial<QueryRecord>): QueryRecord =>
  ({ query_id: "q", phase: "history", state: "finished", source: "sql_editor", ...over }) as QueryRecord;

describe("lastOf", () => {
  it("has nothing to offer without a query from an editor", () => {
    expect(lastOf([])).toBeNull();
    expect(lastOf([row({ source: "job_run" }), row({ source: "agent" }), row({ source: "notebook" })])).toBeNull();
  });

  it("takes the newest by the time it was sent, whatever the list's order", () => {
    const old = row({ query_id: "old", phase: "live", state: "running", submitted_at: "2026-12-24T09:00:00Z" });
    const last = row({ query_id: "new", submitted_at: "2026-12-24T10:00:00Z" });
    expect(lastOf([old, last])?.query_id).toBe("new");
    expect(lastOf([last, old])?.query_id).toBe("new");
  });

  it("knows a live console query by its statement", () => {
    const live = { phase: "live", state: "running", source: "other", submitted_at: "2026-12-24T10:00:00Z" } as const;
    expect(lastOf([row(live)])).toBeNull();
    expect(lastOf([row({ ...live, query_id: "mine", statement_id: "stmt_1" })])?.query_id).toBe("mine");
  });

  it("leaves out an ended query of an unnamed client", () => {
    expect(lastOf([row({ source: "other", statement_id: "stmt_1" })])).toBeNull();
  });
});
