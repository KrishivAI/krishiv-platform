// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { zoneChoices, zoneName } from "./zones.ts";

describe("time zones", () => {
  it("read by today's IANA names, UTC first, a saved zone kept", () => {
    expect(zoneName("Asia/Calcutta")).toBe("Asia/Kolkata");
    expect(zoneName("Europe/Berlin")).toBe("Europe/Berlin");
    expect(zoneChoices(["Europe/Kiev", "Asia/Calcutta", "UTC", "Africa/Abidjan"], ["Mars/Olympus"])).toEqual([
      "UTC",
      "Africa/Abidjan",
      "Asia/Kolkata",
      "Europe/Kyiv",
      "Mars/Olympus",
    ]);
  });
});
