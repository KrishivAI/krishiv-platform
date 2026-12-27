// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { openTab, tabHref } from "./tabs.ts";

const at = (path: string) => new URL(path, "https://console.test");
const ids = ["overview", "columns", "history"] as const;

describe("openTab", () => {
  it("opens the tab in the address", () => {
    expect(openTab(at("/t?tab=history"), ids)).toBe("history");
  });
  it("opens the first tab without a part, or with one the page does not have", () => {
    expect(openTab(at("/t"), ids)).toBe("overview");
    expect(openTab(at("/t?tab=lineage"), ids)).toBe("overview");
  });
});

describe("tabHref", () => {
  it("gives the first tab the page's own address", () => {
    expect(tabHref(at("/t?tab=columns"), "overview", "overview")).toBe("/t");
  });
  it("keeps the other query parts and drops those of one tab", () => {
    expect(tabHref(at("/t?branch=dev&prefix=a%2Fb"), "history", "overview", ["prefix"])).toBe(
      "/t?branch=dev&tab=history",
    );
  });
  it("keeps an escaped path", () => {
    expect(tabHref(at("/c/a%20b"), "columns", "overview")).toBe("/c/a%20b?tab=columns");
  });
});
