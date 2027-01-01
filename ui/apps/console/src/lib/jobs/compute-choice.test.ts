// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { computeChoices, computeText } from "./compute-choice";

const COMPUTES = [{ name: "etl-10" }, { name: "etl-2" }];
const SIZES = [
  { name: "small", available: true },
  { name: "large", available: true },
  { name: "huge", available: false },
];

describe("the compute choices", () => {
  it("lists shared computes by name and the available sizes in the server's order", () => {
    expect(computeChoices(COMPUTES, SIZES, "auto")).toEqual({
      shared: [
        { value: "shared:etl-2", name: "etl-2" },
        { value: "shared:etl-10", name: "etl-10" },
      ],
      sizes: [
        { value: "job:small", name: "small" },
        { value: "job:large", name: "large" },
      ],
      other: null,
    });
  });

  it.each(["shared:etl-2", "job:large"])("knows %s", (value) => {
    expect(computeChoices(COMPUTES, SIZES, value).other).toBeNull();
  });

  it.each(["shared:gone", "job:huge", "job:etl-2"])("keeps the saved %s it does not know", (value) => {
    expect(computeChoices(COMPUTES, SIZES, value).other).toBe(value);
  });

  it("keeps the saved compute while the lists are not read", () => {
    expect(computeChoices([], [], "shared:etl-2").other).toBe("shared:etl-2");
  });
});

it.each([
  ["auto", "Automatic"],
  ["", "Automatic"],
  ["shared:etl", "etl"],
  ["job:small", "small, made for each run"],
  ["later-form", "later-form"],
])("says the compute %s as %s", (value, text) => {
  expect(computeText(value)).toBe(text);
});
