// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { readAlert } from "./document.ts";
import { readQuery } from "./query.ts";

const THRESHOLD = { type: "threshold", column: "n", reduce: "max", operator: "gte", threshold: 5 };

describe("readAlert", () => {
  it("reads every field the page shows", () => {
    expect(
      readAlert({
        version: 1,
        title: "Late orders",
        saved_query: "late",
        parameters: { region: "EU", days: 7 },
        condition: THRESHOLD,
        every_minutes: 15,
        for_seconds: 600,
        on_no_data: "ok",
        panel: { dashboard: "sales", panel: "late" },
      }),
    ).toEqual({
      title: "Late orders",
      query: "late",
      parameters: { region: "EU" },
      condition: THRESHOLD,
      everyMinutes: 15,
      forSeconds: 600,
      onNoData: "ok",
      dashboard: "sales",
    });
  });

  it.each([
    ["a kind of condition it does not know", { ...THRESHOLD, type: "anomaly" }],
    ["a reduction it does not know", { ...THRESHOLD, reduce: "p99" }],
    ["an operator it does not know", { ...THRESHOLD, operator: "like" }],
    ["a limit that is no number", { ...THRESHOLD, threshold: "5" }],
    ["no condition", undefined],
  ])("has no condition for %s", (_, condition) => {
    expect(readAlert({ condition }).condition).toBeNull();
  });

  it("survives a document that is none", () => {
    for (const d of [null, undefined, "x", []]) expect(readAlert(d)).toMatchObject({ title: "", parameters: {} });
  });
});

describe("readQuery", () => {
  it("reads the text, the compute and the parameters", () => {
    const parameters = [
      { name: "region", type: "string", default: "EU" },
      { name: "days", type: "int" },
      { type: "int" },
    ];
    expect(readQuery({ title: "Late", sql: "SELECT 1", compute: "bi", parameters })).toEqual({
      title: "Late",
      sql: "SELECT 1",
      compute: "bi",
      parameters: [
        { name: "region", type: "string", default: "EU" },
        { name: "days", type: "int", default: null },
      ],
    });
  });

  it("has no compute when the query names none", () => {
    expect(readQuery({ sql: "SELECT 1" })).toMatchObject({ compute: null, parameters: [] });
  });
});
