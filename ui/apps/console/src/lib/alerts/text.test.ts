// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { OPERATORS, REDUCES } from "./document.ts";
import { conditionText, everyText, holdText, noDataText, numberText, parametersText, whyText } from "./text.ts";

describe("numberText", () => {
  it.each([
    [1234.5, "1,234.5"],
    [0, "0"],
    [-0.25, "-0.25"],
    [0.1 + 0.2, "0.3"],
    [123456789012345, "123,456,789,012,345"],
    [1e20, "1E20"],
    [0.0000001, "1E-7"],
  ])("%d", (n, text) => {
    expect(numberText(n, "en")).toBe(text);
  });
});

describe("conditionText", () => {
  it("is one sentence", () => {
    const c = { type: "threshold", column: "late", reduce: "max", operator: "gt", threshold: 1000 } as const;
    expect(conditionText(c, "en")).toBe("Triggers when the highest value of late is above 1,000.");
    expect(conditionText({ type: "any_rows" })).toBe("Triggers when the query returns any row.");
  });

  it("differs for every reduction and operator", () => {
    const all = REDUCES.flatMap((reduce) =>
      OPERATORS.map((operator) => conditionText({ type: "threshold", column: "n", reduce, operator, threshold: 1 })),
    );
    expect(new Set(all).size).toBe(REDUCES.length * OPERATORS.length);
  });
});

describe("the schedule", () => {
  it("says how often and how long", () => {
    expect(everyText(60)).toBe("Every 1 hour, not running yet");
    expect(holdText(0)).toBe("The first evaluation that meets the condition");
    expect(holdText(600)).toBe("The condition has held for 10 minutes");
    expect(holdText(90, "en")).toMatch(/held for 1\D+30/);
  });
});

describe("the rest", () => {
  it("names what no data counts as", () => {
    expect(noDataText("triggered")).toBe("Counts as Triggered");
  });

  it("explains an error it knows and shows the class of one it does not", () => {
    expect(whyText("KRISHIV_ALERT_TIMED_OUT")).toBe("It took too long");
    expect(whyText("KRISHIV_COMPUTE_NOT_FOUND")).toBe("The compute is gone, or the person it runs as cannot use it");
    expect(whyText("TABLE_OR_VIEW_NOT_FOUND")).toBe("TABLE_OR_VIEW_NOT_FOUND");
  });

  it("lists parameters", () => {
    expect(parametersText({ region: "EU", days: "7" })).toBe("region = EU, days = 7");
  });
});
