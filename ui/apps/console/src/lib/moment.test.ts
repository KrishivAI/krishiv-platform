// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const zone = vi.hoisted(() => ({ name: "UTC" }));
vi.mock("#lib/i18n/runtime.svelte.ts", async (original) => ({
  ...(await original<object>()),
  timeZone: () => zone.name,
}));
import { momentText } from "./moment.ts";

beforeEach(() => (zone.name = "UTC"));
afterEach(() => vi.restoreAllMocks());

const now = Date.parse("2026-12-31T09:10:00Z");
// The formatter puts a narrow space before AM.
const said = (iso: string) => momentText(iso, now).replace(/\u202f/g, " ");

it("says today and yesterday with the time, and an earlier day by its date", () => {
  expect(said("2026-12-31T00:05:00Z")).toBe("today at 12:05 AM");
  expect(said("2026-12-30T23:55:00Z")).toBe("yesterday at 11:55 PM");
  expect(said("2026-12-29T23:55:00Z")).toBe("on Dec 29, 2026");
});

it("counts days in the viewer's time zone", () => {
  zone.name = "America/Los_Angeles";
  expect(said("2026-12-31T07:59:00Z")).toBe("yesterday at 11:59 PM");
  zone.name = "Pacific/Auckland";
  expect(said("2026-12-30T11:00:00Z")).toBe("today at 12:00 AM");
});
