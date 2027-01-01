// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { computesLine } from "./computes-line.ts";
import { systemLine, usageLine } from "./lines.ts";
import { joined } from "#lib/settings/joined.ts";

const nf = new Intl.NumberFormat("en");
const AT = Date.parse("2026-12-31T09:00:00Z");

describe("the lines of the settings overview", () => {
  it("joins what is there", () => {
    expect(joined(["3 people", ""])).toBe("3 people");
    expect(joined(["3 people", "1 asks for access"])).toBe("3 people, 1 asks for access");
  });
  it("counts the computes by how they are, what is broken first", () => {
    const line = (...states: string[]) => computesLine(states.map((state) => ({ state })) as never, nf);
    expect(line()).toEqual({ text: "None yet" });
    expect(line("running", "stopped")).toEqual({ text: "1 running, 1 stopped" });
    expect(line("running", "queued", "failed")).toEqual({ text: "1 not working, 1 running, 1 starting", tone: "err" });
  });
  it("says what the month used, of the budget where there is one, and marks a used-up one", () => {
    const budget = { unit: "core_hours", amount: 200 } as const;
    expect(usageLine(86, AT, nf, budget)).toEqual({ text: "86 of 200 core hours in December" });
    expect(usageLine(200, AT, nf, budget)?.tone).toBe("warn");
    expect(usageLine(86.4, AT, nf)?.text).toMatch(/^86 .*in December$/);
    expect(usageLine(null, AT, nf, budget)).toBeUndefined();
  });
  it("says how the system is, and nothing for a state it does not know", () => {
    expect(systemLine("ok")).toEqual({ text: "Everything works" });
    expect(systemLine("failing")?.tone).toBe("err");
    expect(systemLine(undefined)).toBeUndefined();
    expect(systemLine("later" as never)).toBeUndefined();
  });
});
