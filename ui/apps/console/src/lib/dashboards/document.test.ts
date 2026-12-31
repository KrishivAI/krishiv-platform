// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { computeKey, computeOf, hasRows, readDashboard, variablePlaces } from "./document.ts";

const panel = (id: string, x: number, y: number, type: string) => ({
  id,
  title: id,
  grid: { x, y, w: 4, h: 4 },
  source: { type: "sql", sql: "SELECT 1" },
  viz: { type },
});

describe("computeOf", () => {
  it("is the dashboard's own, else the one named default, and no other", () => {
    const d = readDashboard({ panels: [] });
    expect(computeOf({ ...d, compute: "bi" }, ["default"])).toBe("bi");
    expect(computeOf(d, ["bi", "default"])).toBe("default");
    expect(computeOf(d, ["bi", "Default"])).toBe("Default");
    expect(computeOf(d, ["bi"])).toBeUndefined();
  });
});

describe("computeKey", () => {
  it("is one for the names the server takes for one compute", () => {
    expect(computeKey("ETL")).toBe(computeKey("etl"));
    expect(computeKey("CAFE\u0301")).toBe(computeKey("caf\u00e9"));
    expect(computeKey("etl-m")).not.toBe(computeKey("etl_m"));
  });
});

describe("readDashboard", () => {
  it("puts the panels in reading order, and the numbers first on a phone", () => {
    const d = readDashboard({
      panels: [panel("c", 0, 4, "number"), panel("b", 6, 0, "line"), panel("a", 0, 0, "table")],
    });
    expect(d.panels.map((p) => p.id)).toEqual(["a", "b", "c"]);
  });

  it("reads a document it does not know without failing", () => {
    const d = readDashboard({
      refresh: "constructor",
      variables: [{ name: "v", kind: { type: "later" } }, 3],
      panels: [{ ...panel("a", 11, 0, "map"), grid: { x: 11, y: -2, w: 9, h: 0 } }, panel("a", 0, 0, "bar"), null],
    });
    expect(d.refresh).toBe("off");
    expect(d.variables).toEqual([]);
    expect(d.panels).toHaveLength(1);
    expect(d.panels[0]).toMatchObject({ grid: { x: 11, y: 0, w: 1, h: 1 }, viz: { type: "unknown" } });
    expect(readDashboard(null).panels).toEqual([]);
  });

  it("knows which panels have rows", () => {
    const [text, bar] = readDashboard({ panels: [panel("t", 0, 0, "text"), panel("b", 4, 0, "bar")] }).panels;
    expect([text && hasRows(text), bar && hasRows(bar)]).toEqual([false, true]);
  });

  it("places each shown filter at its stored entry, past the ones it cannot offer", () => {
    const doc = {
      variables: [
        { name: "team", kind: { type: "range" } },
        { name: "region", kind: { type: "list", values: ["north"] } },
      ],
    };
    expect(readDashboard(doc).variables.map((v) => v.name)).toEqual(["region"]);
    expect(variablePlaces(doc)).toEqual([1]);
  });
});
