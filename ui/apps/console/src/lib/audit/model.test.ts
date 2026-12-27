// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";
import {
  addressOf,
  filtersOf,
  jsonText,
  NO_FILTERS,
  objectHistory,
  objectName,
  paramsOf,
  problemOf,
  searchOf,
  suggestions,
  valueText,
  whoText,
  type AuditEntry,
} from "./model.ts";

const NOW = Date.parse("2026-11-28T17:41:00Z");
const dates = (from: string, to: string) => ({ ...NO_FILTERS, time: "dates" as const, from, to });

describe("the object of a record", () => {
  const names = new Map([["team_a", "analytics"]]);
  const about = (object: object | null) => objectName({ object } as AuditEntry, names);
  it("has the record's own name first, then today's name of a person or team, else none", () => {
    expect(about({ kind: "principal", id: "team_a", name: "old name" })).toBe("old name");
    expect(about({ kind: "principal", id: "team_a" })).toBe("analytics");
    expect(about({ kind: "table", id: "tbl_x" })).toBe("");
    expect(about(null)).toBe("");
  });
});

describe("the address", () => {
  it("holds a search and gives it back", () => {
    const f = { ...dates("2026-11-01", "2026-11-03"), action: "table.", principal: "usr_1", outcome: "denied" };
    expect(filtersOf(new URLSearchParams(searchOf(f)))).toEqual(f);
  });
  it("is empty for the default search, and drops what it does not know", () => {
    expect(searchOf(NO_FILTERS)).toBe("");
    expect(filtersOf(new URLSearchParams("time=99y&from=2026-01-01&x=1"))).toEqual(NO_FILTERS);
  });
  it("keeps a page's own parameters, and adds the open record last", () => {
    const search = searchOf({ ...NO_FILTERS, action: "table.", time: "7d" });
    expect(addressOf("/w/acme/access/usr_1", search, { tab: "activity" }, "evt_1")).toBe(
      "/w/acme/access/usr_1?tab=activity&action=table.&time=7d&record=evt_1",
    );
    expect(addressOf("/w/acme/audit", "", {})).toBe("/w/acme/audit");
  });
  it("links to an object's history", () => {
    expect(searchOf(objectHistory("table", "tbl_1"))).toBe("?object_kind=table&object_id=tbl_1&time=30d");
  });
});

describe("the query", () => {
  it("ends at the time of the search", () => {
    expect(paramsOf({ ...NO_FILTERS, action: "table." }, NOW)).toEqual({
      action: "table.",
      from: "2026-11-27T17:41:00.000Z",
      to: "2026-11-28T17:41:00.000Z",
    });
  });
  it("takes whole days, the last one included, and never the future", () => {
    const q = paramsOf(dates("2026-11-01", "2026-11-02"), NOW);
    expect(q.from).toBe(new Date(2026, 10, 1).toISOString());
    expect(q.to).toBe(new Date(2026, 10, 3).toISOString());
    expect(paramsOf(dates("2026-11-27", "2026-11-28"), NOW).to).toBe(new Date(NOW).toISOString());
  });
  it("refuses dates the server would refuse", () => {
    expect(problemOf(NO_FILTERS, NOW)).toBe("");
    expect(problemOf(dates("2026-11-01", "2026-11-28"), NOW)).toBe("");
    expect(problemOf(dates("2026-11-01", ""), NOW)).toBe("Give both dates.");
    expect(problemOf(dates("2026-11-05", "2026-11-01"), NOW)).toMatch(/must not be after/);
    expect(problemOf(dates("2026-12-05", "2026-12-06"), NOW)).toMatch(/in the future/);
    expect(problemOf(dates("2026-09-01", "2026-11-01"), NOW)).toBe("Give at most 31 days.");
  });
  it("counts calendar days where summer time ends", () => {
    vi.stubEnv("TZ", "Europe/Berlin");
    const october = dates("2026-10-01", "2026-10-31");
    const { from, to } = paramsOf(october, NOW);
    expect([from, to]).toEqual(["2026-09-30T22:00:00.000Z", "2026-10-31T23:00:00.000Z"]);
    expect(problemOf(october, NOW)).toBe("");
    expect(problemOf(dates("2026-10-01", "2026-11-01"), NOW)).toBe("Give at most 31 days.");
    vi.unstubAllEnvs();
  });
});

describe("the record", () => {
  it("suggests a start only where it covers more than one action", () => {
    expect(suggestions([{ action: "table.create" }, { action: "table.drop" }, { action: "user.add" }])).toEqual([
      "table.",
      "table.create",
      "table.drop",
      "user.add",
    ]);
  });
  it("names who acted, also when nobody was signed in", () => {
    const e = { outcome: "allowed", changes: [] } as unknown as AuditEntry;
    expect(whoText({ ...e, principal: { id: "usr_1", name: "Mara" } })).toBe("Mara");
    expect(whoText(e)).toBe("The platform");
    expect(whoText({ ...e, outcome: "denied" })).toBe("No signed-in person");
  });
  it("shows a secret only as changed, and nothing for empty details", () => {
    expect(valueText("<changed>")).toBe("Changed (secret, not recorded)");
    expect(valueText(null)).toBe("Not set");
    expect(valueText({ a: 1 })).toBe('{"a":1}');
    expect(jsonText({})).toBe("");
    expect(jsonText({ a: 1 })).toContain('"a": 1');
  });
});
