// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import {
  canText,
  defaultLifetime,
  expiry,
  lastUsedText,
  LIFETIME_DEFAULT,
  LIFETIMES,
  lifetimeChoices,
  newTokenBody,
  workspacesText,
} from "./model";

const NOW = Date.parse("2026-11-28T12:00:00Z");
const DAY = 86_400_000;
const date = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeZone: "UTC" });

describe("newTokenBody", () => {
  it("trims the name, sends one workspace, and ends the lifetime's days ahead", () => {
    expect(newTokenBody("  superset-prod ", "read", "ws_1", 90, NOW)).toEqual({
      name: "superset-prod",
      scope: "read",
      workspaces: ["ws_1"],
      expires_at: "2027-02-26T12:00:00.000Z",
    });
  });

  it("leaves out workspaces for every workspace (never an empty array) and the end for the organization's longest", () => {
    expect(newTokenBody("ci", "run", "", null, NOW)).toEqual({ name: "ci", scope: "run" });
  });

  it("never sends an end for a choice equal to the organization's longest, so a clock ahead of the server is not refused", () => {
    for (const max of [30, 90, 365]) {
      const longest = lifetimeChoices(max).filter((d) => d !== null && d >= max);
      expect(longest).toEqual([]);
    }
    expect(newTokenBody("ci", "read", "", defaultLifetime(30), NOW)).toEqual({ name: "ci", scope: "read" });
  });

  it("defaults to 90 days, one of the offered lifetimes", () => {
    expect(LIFETIME_DEFAULT).toBe(90);
    expect(LIFETIMES).toContain(LIFETIME_DEFAULT);
  });
});

describe("the organization's longest lifetime", () => {
  it("offers no choice past it, and keeps the organization's longest", () => {
    expect(lifetimeChoices(365)).toEqual([7, 30, 90, 180, null]);
    expect(lifetimeChoices(400)).toEqual([7, 30, 90, 180, 365, null]);
    expect(lifetimeChoices(30)).toEqual([7, null]);
    expect(lifetimeChoices(60)).toEqual([7, 30, null]);
    expect(lifetimeChoices(1)).toEqual([null]);
  });
  it("defaults to 90 days, or the longest choice under a smaller maximum", () => {
    expect(defaultLifetime(365)).toBe(90);
    expect(defaultLifetime(60)).toBeNull();
    expect(defaultLifetime(90)).toBeNull();
    expect(defaultLifetime(91)).toBe(90);
    expect(defaultLifetime(3)).toBeNull();
  });
});

describe("canText and lastUsedText", () => {
  const names = new Map([["ws_1", "acme"]]);
  const dateTime = new Intl.DateTimeFormat("en", { dateStyle: "medium", timeStyle: "short", timeZone: "UTC" });
  it("puts the scope before the workspaces, as the wireframe", () => {
    expect(canText({ scope: "read", workspaces: ["ws_1"] }, names)).toBe("Read, acme");
    expect(canText({ scope: "run", workspaces: [] }, names)).toBe("Read and run jobs, every workspace");
    expect(canText({ scope: "write", workspaces: [] }, names)).toBe("Read and write, every workspace");
  });
  it("names the client after the time when the server knows it", () => {
    expect(lastUsedText({ last_used_at: "2026-11-28T02:00:00Z", last_used_client: "Airflow 3.1" }, dateTime)).toBe(
      "Nov 28, 2026, 2:00 AM, Airflow 3.1",
    );
    expect(lastUsedText({ last_used_at: "2026-11-28T02:00:00Z" }, dateTime)).toBe("Nov 28, 2026, 2:00 AM");
    expect(lastUsedText({}, dateTime)).toBe("Never");
  });
});

describe("workspacesText", () => {
  const names = new Map([["ws_1", "acme"]]);
  it("names known workspaces and keeps the id of others", () => {
    expect(workspacesText(["ws_1", "ws_9"], names)).toBe("acme, ws_9");
  });
  it("says every workspace for an empty list", () => {
    expect(workspacesText([], names)).toBe("every workspace");
  });
});

describe("expiry", () => {
  it("shows the date when it is a week or more away", () => {
    expect(expiry(new Date(NOW + 27 * DAY).toISOString(), NOW, date)).toEqual({ text: "Dec 25, 2026", tone: "plain" });
  });
  it("warns within a week, and on the last day", () => {
    expect(expiry(new Date(NOW + 4 * DAY + 3_600_000).toISOString(), NOW, date)).toEqual({
      text: "in 4 days",
      tone: "soon",
    });
    expect(expiry(new Date(NOW + 1 * DAY).toISOString(), NOW, date).text).toBe("in 1 day");
    expect(expiry(new Date(NOW + 3_600_000).toISOString(), NOW, date)).toEqual({ text: "today", tone: "soon" });
  });
  it("says expired once past, and no expiry when the server gives none", () => {
    expect(expiry(new Date(NOW - 1).toISOString(), NOW, date)).toEqual({ text: "Expired", tone: "gone" });
    expect(expiry(undefined, NOW, date)).toEqual({ text: "Does not expire", tone: "plain" });
  });
});
