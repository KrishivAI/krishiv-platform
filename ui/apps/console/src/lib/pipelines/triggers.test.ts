// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import {
  draftOf,
  lagAllowed,
  lagParts,
  lagSeconds,
  lagText,
  nextRun,
  problemAt,
  triggerOf,
  type TriggerState,
} from "./triggers.ts";

describe("a target lag", () => {
  it("is said in the largest whole unit", () => {
    expect(lagParts(7200)).toEqual({ amount: 2, unit: "hour" });
    expect(lagParts(5400)).toEqual({ amount: 90, unit: "minute" });
    expect(lagParts(61)).toEqual({ amount: 61, unit: "second" });
    expect(lagText(86_400, "en")).toBe("1 day");
  });
  it("must be a whole number within the limits", () => {
    expect(lagSeconds("15", "minute")).toBe(900);
    for (const wrong of ["", "1.5", "-1", "ten"]) expect(lagAllowed(lagSeconds(wrong, "hour"))).toBe(false);
    expect(lagAllowed(59)).toBe(false);
    expect(lagAllowed(60)).toBe(true);
    expect(lagAllowed(2_678_401)).toBe(false);
  });
});

describe("the triggers of a pipeline", () => {
  it("come back as they were, also a kind that is not known", () => {
    const triggers = [
      { kind: "cron", expression: "0 6 * * *", time_zone: "Europe/Berlin" },
      { kind: "target_lag", seconds: 5400 },
      { kind: "file_arrival", path: "/in" },
    ] as unknown as TriggerState["trigger"][];
    expect(triggers.map((t) => triggerOf(draftOf(t)))).toEqual(triggers);
  });
  it("start next at the earliest time", () => {
    const at = (next_run_at?: string) => ({ trigger: { kind: "x" }, next_run_at }) as unknown as TriggerState;
    expect(nextRun([at("2026-11-29T06:00:00Z"), at(), at("2026-11-28T20:00:00Z")])).toEqual({
      at: "2026-11-28T20:00:00Z",
      zone: undefined,
    });
    const cron = { kind: "cron", expression: "0 6 * * *", time_zone: "Europe/Berlin" };
    const daily: TriggerState = { trigger: cron, next_run_at: "2026-11-28T05:00:00Z" };
    expect(nextRun([at("2026-11-29T06:00:00Z"), daily])).toEqual({ at: "2026-11-28T05:00:00Z", zone: "Europe/Berlin" });
    expect(nextRun([at()])).toBeUndefined();
  });
  it("find the server's problem with one of them", () => {
    const details = [{ field: "triggers[1].expression", problem: "matches no date to come" }];
    expect(problemAt(details, 1, "expression")).toBe("matches no date to come");
    expect(problemAt(details, 1)).toBeUndefined();
    expect(problemAt(undefined, 1)).toBeUndefined();
  });
});
