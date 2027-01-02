// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it } from "vitest";
import { kindOf, kindText, viewHref } from "./views.ts";

describe("the list of materialized views", () => {
  it("links to the updates of a view, each part of its name encoded", () => {
    expect(viewHref("acme", "main.sales.by day")).toBe("/w/acme/catalog/main/sales/by%20day?tab=updates");
  });
  it("has no link for a name that it cannot split", () => {
    expect(viewHref("acme", "main.sales.by.day")).toBeUndefined();
  });
  it("takes only the kinds it knows from the address, and shows others as they are", () => {
    expect(kindOf("streaming_table")).toBe("streaming_table");
    expect(kindOf("table")).toBeUndefined();
    expect(kindText("snapshot")).toBe("snapshot");
  });
});
