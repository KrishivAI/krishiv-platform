// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// TA5.9's check of the catalog: a message with a value, one with a plural, and the pseudo-locale.
import { afterEach, describe, expect, it } from "vitest";
import * as m from "./gen/invite.ts";
import * as auth from "./gen/auth.ts";
import { locale, msg, pickLocale, register, setLocale, setTimeZone, timeZone } from "./runtime.svelte.ts";

afterEach(async () => {
  await setLocale("en");
});

describe("message catalog", () => {
  it("fills a value", () => {
    expect(m.until({ date: "Dec 8, 2026" })).toBe("This invitation expires on Dec 8, 2026.");
  });

  it("chooses the plural form by the locale's rules and formats the count", () => {
    expect(auth.rateLimited({ count: 1 })).toBe("Too many attempts. Try again in 1 minute.");
    expect(auth.rateLimited({ count: 3 })).toBe("Too many attempts. Try again in 3 minutes.");
    expect(auth.rateLimited({ count: 1200 })).toBe("Too many attempts. Try again in 1,200 minutes.");
  });

  it("switches to the generated pseudo-locale, about 40% longer, placeholders kept", async () => {
    const en = m.until({ date: "x" });
    await setLocale("en-XA");
    const xa = m.until({ date: "x" });
    expect(xa).toMatch(/^\[Thîš .* x\. ·+\]$/);
    expect(xa.length).toBeGreaterThanOrEqual(Math.floor(en.length * 1.4));
    expect(auth.rateLimited({ count: 2 })).toBe("[Töö máñý áttémptš. Trý ágáîñ îñ 2 mîñütéš. ··················]");
  });

  it("picks a supported locale from the browser's list", () => {
    expect(pickLocale(["de-DE", "en-GB"])).toBe("en");
    expect(pickLocale(["en-XA"])).toBe("en-XA");
    expect(pickLocale(["fr"])).toBe("en");
  });

  it("loads an area that registers while a switch is loading", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    register("slowA", { "en-XA": async () => (await gate, { default: { one: "[slow A]" } }) });
    const switching = setLocale("en-XA");
    register("lateB", { "en-XA": async () => ({ default: { one: "[late B]" } }) });
    release();
    await switching;
    await Promise.resolve();
    expect(msg("slowA", "one", "slow A")).toBe("[slow A]");
    expect(msg("lateB", "one", "late B")).toBe("[late B]");
  });

  it("keeps the last choice when an older switch's tables arrive after it", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    register("slowC", { "en-XA": async () => (await gate, { default: { one: "[slow C]" } }) });
    const older = setLocale("en-XA");
    await setLocale("en");
    release();
    await older;
    expect(locale()).toBe("en");
    expect(msg("slowC", "one", "slow C")).toBe("slow C");
  });

  // Last: the failing area stays registered, so a later switch to en-XA would try it again.
  it("keeps the base text when a late area's table fails to load", async () => {
    await setLocale("en-XA");
    register("brokenD", { "en-XA": () => Promise.reject(new Error("chunk failed")) });
    await new Promise((r) => setTimeout(r, 0));
    expect(msg("brokenD", "one", "broken D")).toBe("broken D");
  });
});

describe("time zone", () => {
  afterEach(() => setTimeZone(undefined));

  it("keeps a zone the browser knows and falls back to the browser's for the rest", () => {
    expect(timeZone()).toBeUndefined();
    setTimeZone("Asia/Kolkata");
    expect(timeZone()).toBe("Asia/Kolkata");
    const day = new Intl.DateTimeFormat("en", { timeZone: timeZone(), hour: "numeric", hourCycle: "h23" });
    expect(day.format(new Date("2026-12-01T20:00:00Z"))).toBe("01");
    setTimeZone("Mars/Olympus_Mons");
    expect(timeZone()).toBeUndefined();
    setTimeZone("Asia/Kolkata");
    setTimeZone(null);
    expect(timeZone()).toBeUndefined();
  });
});
