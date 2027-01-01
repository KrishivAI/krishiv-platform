// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { keptRows } from "./queries.ts";

describe("keptRows", () => {
  const rows = { columns: [], rows: [], more: false };
  const late = { type: "saved_query", name: "late" } as const;
  const last = (id: string) => ({ queryKey: ["w", "ws", "dashboard", "rows", id, 100] });

  it("keeps the rows of the same source and not those of another", () => {
    const kept = keptRows();
    kept.of("st1", late);
    expect(kept.of("st2", late)(rows, last("st1"))).toBe(rows);
    expect(kept.of("st3", { type: "saved_query", name: "shops" })(rows, last("st1"))).toBeUndefined();
  });

  it("does not keep those of a query that had the name before", () => {
    const kept = keptRows();
    kept.of("st1", late, "sqry_a/1");
    // A dashboard's run does not say what it reads: it may be another query by now.
    expect(kept.of(undefined, late)(rows, last("st1"))).toBeUndefined();
    // One that starts has not read it yet, then it has and waits for its statement.
    expect(kept.of(undefined, late, "")(rows, last("st1"))).toBeUndefined();
    expect(kept.of(undefined, late, "sqry_b/1")(rows, last("st1"))).toBeUndefined();
    expect(kept.of(undefined, late, "sqry_a/1")(rows, last("st1"))).toBe(rows);
    expect(kept.of("st2", late, "sqry_a/1")(rows, last("st1"))).toBe(rows);
    expect(kept.of("st3", late, "sqry_b/1")(rows, last("st1"))).toBeUndefined();
  });

  it("does not keep a dashboard's rows for a run of the query as it is now", () => {
    const kept = keptRows();
    kept.of("st1", late);
    expect(kept.of(undefined, late, "")(rows, last("st1"))).toBeUndefined();
    expect(kept.of("st2", late, "sqry_b/1")(rows, last("st1"))).toBeUndefined();
    expect(kept.of("st3", late)(rows, last("st1"))).toBe(rows);
  });

  it("knows only the run that is shown and the newest, however often it runs", () => {
    const kept = keptRows();
    kept.of("st1", late);
    kept.of("st2", late)(rows, last("st1"));
    expect(kept.of("st3", late)(rows, last("st1"))).toBe(rows);
    expect(kept.of("st4", late)(rows, last("st2"))).toBeUndefined();
  });
});
