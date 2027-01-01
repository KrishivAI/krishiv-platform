// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { expect, it } from "vitest";
import { methodText, whyText } from "./refresh-text.ts";

it("names the methods it knows and shows the others as they are", () => {
  expect(["initial", "INCREMENTAL", "full", "append"].map(methodText)).toEqual([
    "First fill",
    "Only what changed",
    "Computed in full",
    "append",
  ]);
});

it("prefers the engine's words to its codes, and shows every code", () => {
  expect(whyText({ reason_text: "No change feed.", reasons: ["A"], reason: "A" })).toBe("No change feed.");
  expect(whyText({ reasons: ["A", "B"], reason: "A" })).toBe("A, B");
  // A run's `reason` can be the words.
  expect(whyText({ reasons: ["A", "B"], reason: "No change feed." })).toBe("No change feed.");
  expect(whyText({ reasons: [], reason: "A" })).toBe("A");
  expect(whyText({ reasons: [] })).toBeUndefined();
});
