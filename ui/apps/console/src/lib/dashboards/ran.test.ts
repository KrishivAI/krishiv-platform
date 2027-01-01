// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { readDashboard } from "./document.ts";
import { draftRun, ranFor } from "./ran.ts";

const doc = (sql: string, more: object = {}) =>
  readDashboard({
    title: "Sales",
    compute: "bi",
    time_range: "last_7d",
    variables: [],
    panels: [
      { id: "a", title: "A", grid: { x: 0, y: 0, w: 4, h: 4 }, source: { type: "sql", sql }, viz: { type: "table" } },
    ],
    ...more,
  });
const run = (version: number) => ({ version, panels: [{ panel: "a", statement_id: `st-${version}` }] });

describe("ranFor", () => {
  const three = doc("SELECT 1");
  const [panel] = three.panels;
  if (!panel) throw new Error("no panel");

  it("gives the rows of the version that is shown, and of another one with the same query", () => {
    expect(ranFor(run(3), { 3: three }, three, panel)?.statement_id).toBe("st-3");
    expect(ranFor(run(3), { 3: three, 4: doc("SELECT 1") }, doc("SELECT 1"), panel)?.statement_id).toBe("st-3");
  });

  it("gives none of a version not read here, of another query, or of other values", () => {
    expect(ranFor(run(4), { 3: three }, three, panel)).toBeUndefined();
    expect(ranFor(run(4), { 3: three, 4: doc("SELECT 2") }, three, panel)).toBeUndefined();
    for (const other of [{ time_range: "last_24h" }, { compute: "etl" }])
      expect(ranFor(run(4), { 4: doc("SELECT 1", other) }, three, panel)).toBeUndefined();
    expect(ranFor(undefined, { 3: three }, three, panel)).toBeUndefined();
  });
});

describe("draftRun", () => {
  it("says what a run reads before it has a statement", () => {
    expect(draftRun("a", { state: "starting", saved: "sqry_a/1" })).toEqual({ panel: "a", saved: "sqry_a/1" });
    const run = { statement_id: "st-1" };
    expect(draftRun("a", { state: "ran", run, saved: "sqry_a/1" })).toEqual({ panel: "a", ...run, saved: "sqry_a/1" });
    expect(draftRun("a", { state: "parameters" })).toBeUndefined();
    expect(draftRun("a", undefined)).toBeUndefined();
  });
});
