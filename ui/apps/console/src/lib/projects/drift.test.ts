// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { driftRows, valueTexts, type DriftItem } from "./drift.ts";

const field = (name: string) => ({ name, hidden: false, deployed: 1, now: 2 });
const item = (extra: Partial<DriftItem>): DriftItem => ({
  address: "job/daily",
  object_id: "job_1",
  change: "edited",
  fields: [field("schedule"), field("tasks")],
  ...extra,
});

describe("the rows of the changes", () => {
  it("are one for each field, with the job to open", () => {
    const rows = driftRows([item({})]);
    expect(rows.map((r) => [r.address, r.field?.name, r.job, r.gone])).toEqual([
      ["job/daily", "schedule", "job_1", false],
      ["job/daily", "tasks", "job_1", false],
    ]);
    expect(new Set(rows.map((r) => r.key)).size).toBe(2);
  });

  it("have a key each where two hidden names read the same, and keep it when another field comes before", () => {
    const secret = { name: "(an argument name)", hidden: true, deployed: null, now: null };
    const keys = (fields: DriftItem["fields"]) => driftRows([item({ fields })]).map((r) => r.key);
    const two = keys([secret, secret]);
    expect(new Set(two).size).toBe(2);
    expect(keys([field("a"), secret, secret]).slice(1)).toEqual(two);
  });

  it("are one for a deleted object, which has no page", () => {
    expect(driftRows([item({ change: "deleted", object_id: "job_1", fields: [] })])).toEqual([
      { key: "job/daily", address: "job/daily", gone: true },
    ]);
  });

  it("keep an edited object that names no field, and link only jobs", () => {
    expect(driftRows([item({ address: "table/orders", object_id: "tbl_1", fields: [] })])).toEqual([
      { key: "table/orders", address: "table/orders", gone: false },
    ]);
  });
});

describe("the two values of a field", () => {
  it("are their texts, and nothing where one is not set", () => {
    expect(valueTexts("0 6 * * *", "0 7 * * *")).toEqual(["0 6 * * *", "0 7 * * *"]);
    expect(valueTexts(null, ["a", 1])).toEqual([undefined, '["a",1]']);
    expect(valueTexts(false, 0)).toEqual(["false", "0"]);
  });

  it("are quoted where they would look alike or empty", () => {
    expect(valueTexts("5", 5)).toEqual(['"5"', "5"]);
    expect(valueTexts("a", "a ")).toEqual(['"a"', '"a "']);
    expect(valueTexts("", null)).toEqual(['""', undefined]);
  });

  it("are cut around the first difference when they are long", () => {
    const same = "x".repeat(500);
    const [a, b] = valueTexts(`${same}ONE${same}`, `${same}TWO`);
    expect(a).toBe(`…${"x".repeat(40)}ONE${"x".repeat(117)}…`);
    expect(b).toBe(`…${"x".repeat(40)}TWO`);
    expect(valueTexts(null, same)).toEqual([undefined, `${"x".repeat(160)}…`]);
  });

  it("are whole when asked", () => {
    const long = "x".repeat(500);
    expect(valueTexts(`${long}1`, `${long}2`, Infinity)).toEqual([`${long}1`, `${long}2`]);
  });

  it("are not cut inside a character", () => {
    expect(valueTexts(null, "😀".repeat(200))[1]).toBe(`${"😀".repeat(160)}…`);
  });
});
