// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { figures, healthRows, spanText, systemPart, systemReason, whatToDo, wrongParts } from "./system";

const rows = (counts: Record<string, number>, state = "ok") =>
  figures({ state, counts }, "en").map((f) => [f.name, f.value]);

describe("names and reasons", () => {
  it("are words, and one this console does not know keeps its own name", () => {
    expect(systemPart("signing_key")).toBe("Signing key");
    expect(systemPart("mail")).toBe("mail");
    expect(systemPart("constructor")).toBe("constructor");
    expect(systemReason({ reason: "pool_full" })).toBe("Every database connection is in use, so requests wait for one");
    expect(systemReason({ reason: "timeout" })).toBe("The check did not end in time");
    expect(systemReason({ part: "storage", reason: "error" })).toBe("The storage does not answer");
    expect(systemReason({ reason: "moved" as "slow" })).toBe("Reason: moved");
    expect(systemReason({})).toBeUndefined();
  });

  it("has the backups' own words for the reasons other parts share", () => {
    expect(systemPart("backup")).toBe("Backups");
    const said = (reason: string) => systemReason({ part: "backup", reason });
    expect(said("not_configured")).toBe("Backups are not set up");
    expect(said("not_running")).toBe("The backup worker is not running");
    expect(said("failures")).toBe("The last backups failed");
    expect(said("overdue")).toBe("A backup is overdue");
    expect(said("kit_outdated")).toBe("The recovery kit is out of date");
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
      ["Free space", "215 GB"],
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

it("what is wrong comes failed first; what could not be read is not said to be wrong", () => {
  const parts = ["ok", "unavailable", "attention", "new_state", "failing"].map((state) => ({ state }));
  expect(wrongParts(parts).map((p) => p.state)).toEqual(["failing", "attention"]);
});

it("says what to do about each part, and where to look when it does not know", () => {
  expect(whatToDo({ part: "database", reason: "migrations_behind" })).toContain("Finish it on the machine");
  expect(whatToDo({ part: "disk", reason: "low" })).toBe(whatToDo({ part: "storage", reason: "full" }));
  expect(whatToDo({ part: "backup", reason: "failures" })).toContain("Back up again");
  const other = whatToDo({ part: "mail", reason: "error" });
  expect(other).toContain("The log of Krishiv");
  expect(whatToDo({ part: "constructor" })).toBe(other);
});

describe("the rows", () => {
  const checked_at = "2026-11-28T17:40:56Z";
  const day = (iso: string) => iso.slice(0, 10);
  const of = (...parts: { part: string; state: string; reason?: string; counts?: Record<string, number> }[]) =>
    healthRows({ parts, checked_at }, day, "en");
  const disk = { free_bytes: 4 * 1024 ** 3, free_percent: 2 };

  it("say how each part is, in a fixed order", () => {
    expect(
      of(
        { part: "signing_key", state: "ok", counts: { seconds_left: 40 * 86_400 } },
        { part: "disk", state: "ok", counts: disk },
        { part: "storage", state: "ok" },
        { part: "database", state: "ok", counts: { answer_ms: 3 } },
      ),
    ).toEqual([
      { id: "database", icon: "db", name: "Database", line: "Answers in 3 ms" },
      { id: "storage", icon: "layers", name: "Storage", line: "4.3 GB free, 2%" },
      { id: "signing_key", icon: "key", name: "Signing key", line: "Renews by itself on 2026-12-08" },
    ]);
  });

  it("have one row for the folder and the disk under it, as bad as the worse of them", () => {
    const full = { part: "disk", state: "attention", reason: "low", counts: disk };
    expect(of({ part: "storage", state: "ok" }, full)).toEqual([
      { id: "storage", icon: "warn", tone: "warn", name: "Storage", line: "4.3 GB free, 2%", end: "Nearly full" },
    ]);
    expect(of(full, { part: "storage", state: "failing", reason: "not_writable" })[0]).toMatchObject({
      tone: "err",
      line: "4.3 GB free, 2%",
      end: "Failing",
    });
    expect(of(full, { part: "storage", state: "unavailable", reason: "not_configured" })[0]).toMatchObject({
      end: "Nearly full",
    });
    expect(of({ part: "storage", state: "ok" })[0]).toMatchObject({ line: "Works" });
  });

  it("say when the signing key ends once it did not renew itself", () => {
    const key = (state: string, seconds_left: number) =>
      of({ part: "signing_key", state, reason: "renewal_due", counts: { seconds_left } })[0]?.line;
    expect(key("attention", 12 * 86_400)).toBe("Ends in 12 days");
    expect(key("failing", -2 * 86_400)).toBe("Ended 2 days ago");
  });

  it("say what could not be read, and leave out what is not set up and the backups", () => {
    expect(
      of(
        { part: "database", state: "unavailable", reason: "timeout", counts: { answer_ms: 3 } },
        { part: "collector", state: "unavailable", reason: "not_running" },
        { part: "backup", state: "failing", reason: "failures" },
        { part: "mail", state: "ok" },
      ),
    ).toEqual([
      { id: "database", icon: "warn", tone: "warn", name: "Database", line: "Could not be read" },
      { id: "mail", icon: "pulse", name: "mail", line: "Works" },
    ]);
  });
});
