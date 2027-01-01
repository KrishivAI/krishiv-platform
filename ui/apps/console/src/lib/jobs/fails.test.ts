// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { limitOptions, triesFrom, triesOf, triesOptions } from "./fails.ts";

describe("what a step does when it fails", () => {
  it("reads the typed tries as one of the usual answers", () => {
    expect(triesOf({ retries: "0", backoff: "" })).toBe("0");
    expect(triesOf({ retries: "0", backoff: "90" })).toBe("0");
    expect(triesOf({ retries: " 1 ", backoff: "60" })).toBe("1/60");
  });
  it("gives a saved answer without a wait the server's 30 seconds, which no usual answer has", () => {
    const value = triesOf({ retries: "1", backoff: "" });
    expect(value).toBe("1/30");
    expect(triesOptions().some(([v]) => v === value)).toBe(false);
  });
  it("sets both fields, and leaves a typed wait when it does not try again", () => {
    expect(triesFrom("3/60")).toEqual({ retries: "3", backoff: "60" });
    expect(triesFrom("0")).toEqual({ retries: "0" });
  });
  it("names the limits in the person's words", () => {
    expect(limitOptions("en", "ingest")[0]).toEqual(["", "No limit"]);
    expect(limitOptions("en", "sql").map(([, words]) => words)).toEqual([
      "The usual limit, 1 hour",
      "10 minutes",
      "1 hour",
      "6 hours",
      "24 hours",
    ]);
  });
});
