// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { figures, spanText, systemPart, systemReason, needLook } from "./system";

const rows = (counts: Record<string, number>, state = "ok") =>
  figures({ state, counts }, "en").map((f) => [f.name, f.value]);

describe("names and reasons", () => {
  it("are words, and one this console does not know keeps its own name", () => {
    expect(systemPart("signing_key")).toBe("Signing key");
    expect(systemPart("mail")).toBe("mail");
    expect(systemPart("constructor")).toBe("constructor");
    expect(systemReason({ reason: "pool_full" })).toBe(
      "Every database connection is in use, so requests wait for one.",
    );
    expect(systemReason({ reason: "timeout" })).toContain("did not end in time");
    expect(systemReason({ reason: "moved" as "slow" })).toBe("Reason: moved");
    expect(systemReason({})).toBeUndefined();
  });

  it("has the backups' own words for the reasons other parts share", () => {
    expect(systemPart("backup")).toBe("Backups");
    const said = (reason: string) => systemReason({ part: "backup", reason });
    expect(said("not_configured")).toBe("Backups are not set up.");
    expect(said("not_running")).toBe("The backup worker is not running.");
    expect(said("failures")).toBe("The last backups failed.");
    expect(said("overdue")).toBe("A backup is overdue.");
    expect(said("kit_outdated")).toBe("The recovery kit is out of date.");
    expect(systemReason({ part: "collector", reason: "not_running" })).not.toBe(said("not_running"));
  });
});

describe("figures", () => {
  it("are in their units and in a fixed order", () => {
    expect(rows({ app_pool_size: 6, app_pool_max: 20, app_pool_idle: 4, answer_ms: 3 })).toEqual([
      ["Answer time", "3 ms"],
      ["Connections in use", "2 of 20"],
    ]);
    expect(rows({ free_percent: 43, free_bytes: 214_748_364_800 })).toEqual([
      ["Free space", "200 GiB"],
      ["Free share", "43%"],
    ]);
  });
  it("show the parts of the pool by name when one is missing", () => {
    expect(rows({ app_pool_size: 6 })).toEqual([["app_pool_size", "6"]]);
  });
  it("never show fewer than no connections in use", () => {
    expect(rows({ app_pool_size: 3, app_pool_idle: 4, app_pool_max: 20 })).toEqual([["Connections in use", "0 of 20"]]);
  });
  it("say how long ago a key ended", () => {
    expect(rows({ seconds_left: 1_036_800 })).toEqual([["Time left", "12 days"]]);
    expect(rows({ seconds_left: -7200 })).toEqual([["Ended", "2 hours ago"]]);
  });
  it("of a part that could not be read are not shown", () => {
    expect(rows({ free_bytes: 0 }, "unavailable")).toEqual([]);
  });
  it("this console does not know come last, as numbers", () => {
    expect(rows({ queue: 1200, tasks: 2 })).toEqual([
      ["Tasks", "2"],
      ["queue", "1,200"],
    ]);
  });
});

it("a span is rounded down to whole units", () => {
  expect(spanText(172_799, "en")).toBe("1 day");
  expect(spanText(3599, "en")).toBe("59 minutes");
});

it("what did not pass comes failed first, then attention, then what could not be read", () => {
  const parts = ["ok", "unavailable", "attention", "new_state", "failing"].map((state) => ({ state }));
  expect(needLook(parts).map((p) => p.state)).toEqual(["failing", "attention", "unavailable", "new_state"]);
});
