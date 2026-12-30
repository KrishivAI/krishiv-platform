// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { describe, expect, it, vi } from "vitest";

vi.mock("$app/navigation", () => ({ afterNavigate: () => undefined }));
const { leftPage } = await import("./came-from.svelte.ts");

const at = (path: string, id: string | null = "/(app)/w/[ws]") => ({
  route: { id },
  url: new URL(path, "https://console.test"),
});

describe("the page a person came from", () => {
  const made = at("/w/acme/alerts/new");
  it("is the page left, with its query", () => {
    expect(leftPage(at("/w/acme/catalog/main/sales?tab=grants"), made)).toBe("/w/acme/catalog/main/sales?tab=grants");
  });
  it("is unknown for a tab's first page, a page before sign-in, and the same page", () => {
    expect(leftPage(null, made)).toBeUndefined();
    expect(leftPage(at("/login", "/(public)/login"), made)).toBeUndefined();
    expect(leftPage(at("/nothing", null), made)).toBeUndefined();
    expect(leftPage(at("/w/acme/alerts/new?a=1"), made)).toBeUndefined();
  });
});
