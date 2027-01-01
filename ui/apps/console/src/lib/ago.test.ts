// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { ago } from "./ago.ts";

describe("ago", () => {
  const now = Date.parse("2026-12-25T12:00:00Z");
  it.each([
    ["2026-12-25T12:00:00Z", "now"],
    ["2026-12-25T11:59:18Z", "42 seconds ago"],
    ["2026-12-25T11:58:01Z", "1 minute ago"],
    ["2026-12-25T09:00:00Z", "3 hours ago"],
    ["2026-12-24T11:00:00Z", "yesterday"],
    ["2026-10-20T12:00:00Z", "2 months ago"],
    ["2024-12-01T12:00:00Z", "2 years ago"],
    ["2026-12-25T12:05:00Z", "in 5 minutes"],
  ])("%s reads %s", (iso, text) => {
    expect(ago(iso, "en", now)).toBe(text);
  });

  it("leaves a date it cannot read as it is", () => {
    expect(ago("not a date", "en", now)).toBe("not a date");
  });
});
