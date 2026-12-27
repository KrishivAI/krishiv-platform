// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { heat, hottest, profileRows, shareText, titleOf } from "./profile.ts";

const PLAN = [
  { id: 1, name: "Limit", children: [2] },
  { id: 2, name: "HashJoin", children: [3, 4] },
  { id: 3, name: "Scan readings", children: [] },
  { id: 4, name: "Scan devices", children: [] },
];
const PROFILE = [
  { node_id: 3, name: "Scan readings", time_ms: 5680, share: 0.58 },
  { node_id: 2, name: "HashJoin", time_ms: 940, share: 0.096, rows: 61240 },
  { node_id: 1, name: "Limit", time_ms: 1, share: 0.001 },
];

describe("profileRows", () => {
  it("walks the plan as a tree and joins each node's time by id", () => {
    const rows = profileRows(PLAN, PROFILE);
    expect(rows.map((r) => [r.name, r.depth, r.share])).toEqual([
      ["Limit", 0, 0.001],
      ["HashJoin", 1, 0.096],
      ["Scan readings", 2, 0.58],
      ["Scan devices", 2, null],
    ]);
    expect(rows[1]?.rows).toBe(61240);
  });

  it("is the profile alone, hottest first, when the record holds no plan", () => {
    expect(profileRows(null, PROFILE).map((r) => [r.name, r.depth])).toEqual([
      ["Scan readings", 0],
      ["HashJoin", 0],
      ["Limit", 0],
    ]);
  });
});

describe("hottest", () => {
  it("is the entry with the largest share", () => {
    expect(hottest(PROFILE)?.name).toBe("Scan readings");
    expect(hottest([])).toBeUndefined();
  });
});

describe("heat", () => {
  it("maps a share to one of five gold steps, 0 only for no time", () => {
    expect([null, 0, 0.001, 0.1, 0.3, 0.58, 1].map(heat)).toEqual([0, 0, 1, 1, 2, 3, 4]);
  });
});

describe("shareText", () => {
  it("prints a percentage on every bar, a tenth below 10%", () => {
    expect(shareText(0.58, "en")).toBe("58%");
    expect(shareText(0.096, "en")).toBe("9.6%");
    expect(shareText(0.001, "en")).toBe("0.1%");
  });
});

describe("titleOf", () => {
  it("is the title, else the first comment line, else the statement's first words, else the id", () => {
    expect(titleOf({ id: "q_7", title: "Late devices" })).toBe("Late devices");
    expect(titleOf({ id: "q_7", text: "-- Which devices?\nSELECT 1" })).toBe("Which devices?");
    expect(titleOf({ id: "q_7", text: "--\n-- Which devices?\nSELECT 1" })).toBe("Which devices?");
    expect(titleOf({ id: "q_7", text: "SELECT 1" })).toBe("SELECT 1");
    expect(titleOf({ id: "q_7", text: "--\n\n  SELECT id,\n         name\n  FROM devices" })).toBe(
      "SELECT id, name FROM devices",
    );
    expect(titleOf({ id: "q_7", text: "  \n--\n" })).toBe("q_7");
    expect(titleOf({ id: "q_7", text: null })).toBe("q_7");
  });
  it("cuts a long statement at a word, and one long word at the limit", () => {
    expect(titleOf({ id: "q_7", text: `SELECT ${"abcdefghi, ".repeat(20)}` })).toBe(
      `SELECT ${"abcdefghi, ".repeat(6).trim()}…`,
    );
    expect(titleOf({ id: "q_7", text: "é".repeat(200) })).toBe(`${"é".repeat(80)}…`);
  });
});
