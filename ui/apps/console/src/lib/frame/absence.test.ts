// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
import { describe, expect, it } from "vitest";
import { ApiError } from "#lib/api/client.ts";
import { isNotServed, workspaceHidden } from "./absence";

const missing = new ApiError(404, undefined);
const listed = {
  items: [
    { id: "ws_a", name: "acme" },
    { id: "ws_b", name: "beta" },
  ],
};

describe("a workspace's absence", () => {
  it("is never decided for a listed workspace, even when its capability read answers 404", () => {
    expect(workspaceHidden(missing, listed, "acme")).toBe(false);
  });
  it("takes a workspace's id for its name", () => {
    expect(workspaceHidden(missing, listed, "ws_a")).toBe(false);
    expect(workspaceHidden(missing, listed, "ws_c")).toBe(true);
  });
  it("hides a workspace the list does not name when its capability read answers 404", () => {
    expect(workspaceHidden(missing, listed, "gamma")).toBe(true);
  });
  it("decides nothing when the list has a next page", () => {
    expect(workspaceHidden(missing, { ...listed, next_page_token: "p2" }, "gamma")).toBe(false);
  });
  it("decides nothing before the list is read", () => {
    expect(workspaceHidden(missing, undefined, "acme")).toBe(false);
  });
  it("does not hide on any other failure or on success", () => {
    expect(workspaceHidden(new ApiError(500, undefined), listed, "gamma")).toBe(false);
    expect(workspaceHidden(null, listed, "gamma")).toBe(false);
  });
  it("tells a 404 from other answers", () => {
    expect(isNotServed(missing)).toBe(true);
    expect(isNotServed(new ApiError(403, undefined))).toBe(false);
    expect(isNotServed(new Error("x"))).toBe(false);
  });
});
