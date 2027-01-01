// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { waysLine } from "./ways";
import { dayText } from "#lib/day.ts";
import { lastUsedAt } from "#lib/serviceprincipals/last-used.ts";

const NOW = Date.parse("2026-12-31T09:00:00Z");
const day = (iso: string) => dayText(iso, NOW, "en-GB", "UTC");
const line = (ends: (string | null)[], rules: string[] = []) =>
  waysLine(
    ends.map((expires_at) => ({ expires_at })),
    rules.map((name) => ({ name, system: name.split(",")[0] ?? name })),
    NOW,
    day,
  );

describe("how a service account signs in", () => {
  it("names the end of its token", () => {
    expect(line(["2027-03-30T00:00:00Z"])).toEqual({ text: "Token, works until 30 March 2027", icon: "key" });
    expect(line([null])).toEqual({ text: "Token", icon: "key" });
  });

  it("counts several, with the end that comes first, and leaves out ended ones", () => {
    expect(line(["2027-03-30T00:00:00Z", "2027-02-01T00:00:00Z", "2026-01-01T00:00:00Z"]).text).toBe(
      "2 tokens, the next ends on 1 February 2027",
    );
    expect(line([null, null]).text).toBe("2 tokens");
  });

  it("names what it is connected to", () => {
    expect(line([], ["GitHub Actions, refs/heads/main"])).toEqual({
      text: "GitHub Actions, refs/heads/main",
      icon: "code",
    });
    expect(line([], ["A", "B", "C"]).text).toBe("A and 2 more");
    expect(line([null], ["A"])).toEqual({ text: "Token, A", icon: "key" });
    expect(line(["2027-03-30T00:00:00Z", null], ["GitHub Actions, refs/heads/main", "B"]).text).toBe(
      "2 tokens, GitHub Actions and 1 more",
    );
  });

  it("warns when every token has ended, and says when there is none", () => {
    expect(line(["2026-11-01T00:00:00Z", "2026-12-01T00:00:00Z"])).toEqual({
      text: "Token ended on 1 December",
      icon: "key",
      tone: "warn",
    });
    expect(line([])).toEqual({ text: "No way to sign in yet", icon: "key" });
  });

  it("leaves out connections that have ended, and warns when nothing else is left", () => {
    const rule = (name: string, expires_at: string | null) => ({ name, system: name, expires_at });
    const ways = (ends: string[], rules: Parameters<typeof waysLine>[1]) =>
      waysLine(
        ends.map((expires_at) => ({ expires_at })),
        rules,
        NOW,
        day,
      );
    const over = rule("A", "2026-12-01T00:00:00Z");
    expect(ways([], [over, rule("B", null)])).toEqual({ text: "B", icon: "code" });
    expect(ways(["2027-03-30T00:00:00Z"], [over]).text).toBe("Token, works until 30 March 2027");
    const ended = { text: "Connection ended on 1 December", icon: "code", tone: "warn" };
    expect(ways([], [over])).toEqual(ended);
    expect(ways(["2026-11-01T00:00:00Z"], [over])).toEqual(ended);
  });

  it("finds the last use of all of them", () => {
    expect(
      lastUsedAt([
        { last_used_at: null },
        { last_used_at: "2026-12-30T00:00:00Z" },
        { last_used_at: "2026-12-01T00:00:00Z" },
      ]),
    ).toBe("2026-12-30T00:00:00Z");
    expect(lastUsedAt([{}])).toBeUndefined();
  });
});
