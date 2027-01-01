// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { clock, countRows, partName, quiet, reasonText, windowText } from "./model";
import { overallText } from "./overall";
import { stateView } from "./state";

describe("a state", () => {
  it("has a word and a tone, and one this console does not know keeps its own name", () => {
    expect(stateView("ok")).toEqual({ word: "OK", tone: "ok" });
    expect(stateView("attention").tone).toBe("warn");
    expect(stateView("failing").tone).toBe("err");
    expect(stateView("unavailable").tone).toBe("plain");
    expect(stateView("paused")).toEqual({ word: "paused", tone: "plain" });
  });
  it("of the whole says when a part could not be read, which the server leaves out of it", () => {
    const part = (state: string) => ({ part: "computes", state });
    expect(overallText({ state: "ok", parts: [part("ok")] })).toBe("Everything checked is working.");
    expect(overallText({ state: "ok", parts: [part("ok"), part("unavailable")] })).toBe(
      "Everything checked is working. Not every part could be read.",
    );
    expect(overallText({ state: "unavailable", parts: [part("unavailable")] })).toBe(
      "Nothing could be read, so the state is not known.",
    );
    expect(overallText({ state: "paused", parts: [] })).toBe("State: paused");
  });
});

describe("a reason", () => {
  it("carries the count it is about", () => {
    expect(reasonText({ reason: "compute_failed", counts: { failed: 1 } })).toBe(
      "1 compute has failed or cannot be reached.",
    );
    expect(reasonText({ reason: "failures", counts: { failed: 90, not_own: 40 } })).toContain("40 queries failed");
    expect(reasonText({ reason: "diagnosis_behind", counts: { undiagnosed: 3 } })).toContain("3 queries ended");
  });
  it("without its count names no number", () => {
    for (const reason of ["compute_failed", "failures", "diagnosis_behind"])
      expect(reasonText({ reason }), reason).not.toMatch(/\b0\b/);
  });
  it("is absent without one, and one this console does not know keeps its own name", () => {
    expect(reasonText({})).toBeUndefined();
    expect(reasonText({ reason: null })).toBeUndefined();
    expect(reasonText({ reason: "not_installed" })).toBe("Reason: not_installed");
  });
});

describe("the counts", () => {
  it("come in reading order, the unknown last and by name", () => {
    const counts = { zeta: 2, stopped: 1, failed: 3, running: 4, firing: 5 };
    expect(countRows({ state: "ok", counts }).map((r) => [r.name, r.count])).toEqual([
      ["Running", 4],
      ["Failed", 3],
      ["Stopped", 1],
      ["firing", 5],
      ["zeta", 2],
    ]);
  });
  it("of a part that could not be read are not shown, never zero", () => {
    expect(countRows({ state: "unavailable" })).toEqual([]);
    expect(countRows({ state: "unavailable", counts: { running: 0 } })).toEqual([]);
  });
  it("that are all zero are said in words, for queries only", () => {
    const counts = { finished: 0, failed: 0 };
    expect(quiet({ part: "queries", state: "ok", counts })).toBe(true);
    expect(quiet({ part: "queries", state: "ok", counts: { finished: 1, failed: 0 } })).toBe(false);
    expect(quiet({ part: "queries", state: "unavailable" })).toBe(false);
    expect(quiet({ part: "computes", state: "ok", counts })).toBe(false);
  });
});

it("names a part, a window and a time", () => {
  expect(partName("computes")).toBe("Computes");
  expect(partName("pipelines")).toBe("pipelines");
  expect(windowText("PT24H")).toBe("Last 24 hours");
  expect(windowText("PT1H")).toBe("Window PT1H");
  expect(windowText(undefined)).toBeUndefined();
  expect(clock("2026-11-28T17:40:56Z", "en-GB", "UTC")).toBe("17:40:56");
  expect(clock("soon")).toBe("soon");
});
