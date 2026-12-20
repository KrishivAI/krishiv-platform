// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import type { QueryParameter } from "./document.ts";
import {
  check,
  documentOf,
  emptyAlert,
  everyMinutes,
  holdSeconds,
  readNumber,
  serverProblems,
  valuesOf,
} from "./form.ts";

const REGION: QueryParameter = { name: "region", type: "string", default: null };
const DAYS: QueryParameter = { name: "days", type: "int", default: "7" };
const FULL = { ...emptyAlert(), title: " Late ", name: "late", query: "late_orders", column: " n ", threshold: "5" };

describe("readNumber", () => {
  it("reads numbers as people write them", () => {
    expect(["5", " -2.5 ", ".5", "1e3", "+7", "3."].map(readNumber)).toEqual([5, -2.5, 0.5, 1000, 7, 3]);
  });

  it("refuses everything else", () => {
    for (const t of ["", " ", "x", "0x10", "1,000", "1e999", "Infinity", "NaN", "5%"])
      expect(readNumber(t)).toBeUndefined();
  });
});

describe("the schedule", () => {
  it("takes whole minutes of a day", () => {
    expect(["1", "1440", "0", "1441", "1.5", ""].map((every) => everyMinutes({ every }))).toEqual([
      1,
      1440,
      undefined,
      undefined,
      undefined,
      undefined,
    ]);
  });

  it("keeps the hold in seconds", () => {
    expect(["0", "1.5", "1440", "-1", "1441"].map((hold) => holdSeconds({ hold }))).toEqual([
      0,
      90,
      86400,
      undefined,
      undefined,
    ]);
  });

  it("gives back the seconds it read, also when they are no whole minutes", () => {
    for (const for_seconds of [1, 59, 100, 86399]) {
      expect(holdSeconds(valuesOf("a", { for_seconds }))).toBe(for_seconds);
    }
  });
});

describe("check", () => {
  it("finds nothing wrong with a full form", () => {
    expect(check(FULL, [DAYS], true)).toEqual([]);
  });

  it("names every empty field in the order of the form", () => {
    const empty = { ...emptyAlert(), every: "", hold: "" };
    expect(check(empty, [REGION], true)).toEqual([
      "title",
      "name",
      "query",
      "parameter:region",
      "column",
      "threshold",
      "every",
      "hold",
    ]);
  });

  it("asks for no column or limit when any row triggers", () => {
    expect(check({ ...FULL, kind: "any_rows", column: "", threshold: "" }, [], true)).toEqual([]);
  });

  it("does not judge a name that cannot change", () => {
    expect(check({ ...FULL, name: "Old-Name" }, [], false)).toEqual([]);
    expect(check({ ...FULL, name: "Old-Name" }, [], true)).toEqual(["name"]);
  });
});

describe("documentOf", () => {
  it("makes the document of a new alert", () => {
    expect(documentOf({ ...FULL, hold: "10" }, [])).toEqual({
      version: 1,
      title: "Late",
      saved_query: "late_orders",
      condition: { type: "threshold", column: "n", reduce: "first", operator: "gt", threshold: 5 },
      every_minutes: 60,
      for_seconds: 600,
      on_no_data: "no_data",
    });
  });

  it("gives only the parameters that are filled in and still declared", () => {
    const parameters = { region: "EU", days: "", gone: "x" };
    expect(documentOf({ ...FULL, parameters }, [REGION, DAYS]).parameters).toEqual({ region: "EU" });
    expect(documentOf({ ...FULL, parameters }, [], { parameters })).not.toHaveProperty("parameters");
  });

  it("gives back a document it read, fields it does not know included", () => {
    const before = {
      version: 1,
      title: "Late",
      saved_query: "late_orders",
      parameters: { region: "EU" },
      condition: { type: "threshold", column: "n", reduce: "avg", operator: "ne", threshold: -2.5 },
      every_minutes: 15,
      for_seconds: 100,
      on_no_data: "ok",
      panel: { dashboard: "sales", panel: "late" },
      destinations: [],
      later: { a: 1 },
    };
    expect(documentOf(valuesOf("late", before), [REGION], before)).toEqual(before);
  });
});

describe("serverProblems", () => {
  it("takes the sentences out of the details", () => {
    expect(serverProblems([{ field: "every_minutes", problem: "too often" }, { field: "x" }, null])).toEqual([
      "too often",
    ]);
    expect(serverProblems({ saved_query_version: 4 })).toEqual([]);
  });
});
