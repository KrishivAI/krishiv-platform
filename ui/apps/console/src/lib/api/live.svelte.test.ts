// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { workspaceIds } from "./client";
import { Live, WATCH_POLL_MS } from "./live.svelte.ts";

let live: Live;
let order: string[];
let wsId: string;
const visibility = vi.fn<() => DocumentVisibilityState>();

beforeEach(() => {
  vi.useFakeTimers();
  visibility.mockReturnValue("visible");
  vi.spyOn(document, "visibilityState", "get").mockImplementation(visibility);
  const client = new QueryClient();
  live = new Live(client, ["w", "acme"]);
  order = [];
  wsId = "ws_01h00000000000000000000000";
  vi.spyOn(workspaceIds, "forget").mockImplementation(() => void order.push("forget"));
  vi.spyOn(workspaceIds, "idOf").mockImplementation(async () => wsId);
  vi.spyOn(client, "invalidateQueries").mockImplementation(async (filter) => {
    order.push((filter?.queryKey ?? []).join("/"));
  });
});

afterEach(() => {
  live.destroy();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

it("reads again what a page watches, each branch once, at every interval", () => {
  live.watch(["workspace.member_add", "workspace.member_remove"]);
  vi.advanceTimersByTime(WATCH_POLL_MS - 1);
  expect(order).toEqual([]);
  vi.advanceTimersByTime(1);
  const once = ["forget", "w/acme/workspace_member", "w/acme/role_binding", "w/acme/grant", "w/acme/capabilities"];
  expect(order).toEqual(once);
  vi.advanceTimersByTime(WATCH_POLL_MS);
  expect(order).toEqual([...once, ...once]);
});

it("keeps the workspace ids when nothing watched can rename one", () => {
  live.watch(["compute.state"]);
  vi.advanceTimersByTime(WATCH_POLL_MS);
  expect(order).toEqual(["w/acme/compute"]);
});

it("asks nothing in a hidden tab", () => {
  live.watch(["compute.state"]);
  visibility.mockReturnValue("hidden");
  vi.advanceTimersByTime(WATCH_POLL_MS);
  expect(order).toEqual([]);
});

it("reads nothing more after the last page that watches, and ends with the frame", () => {
  const first = live.watch(["compute.state"]);
  const second = live.watch(["compute.state"]);
  first();
  vi.advanceTimersByTime(WATCH_POLL_MS);
  expect(order).toEqual(["w/acme/compute"]);
  second();
  vi.advanceTimersByTime(WATCH_POLL_MS);
  expect(order).toEqual(["w/acme/compute"]);
  live.destroy();
  expect(vi.getTimerCount()).toBe(0);
});

it("keeps its interval when a page starts its watch anew", () => {
  const stop = live.watch(["setting.update"]);
  vi.advanceTimersByTime(WATCH_POLL_MS - 1);
  stop();
  live.watch(["setting.update"]);
  vi.advanceTimersByTime(1);
  expect(order).toEqual(["w/acme/setting"]);
});

it("reads everything under the root again when the name leads to another workspace", async () => {
  live.watch(["workspace.renamed"]);
  await vi.advanceTimersByTimeAsync(WATCH_POLL_MS);
  expect(order).toEqual(["forget", "w/acme/workspace"]);
  wsId = "ws_01h11111111111111111111111";
  await vi.advanceTimersByTimeAsync(WATCH_POLL_MS);
  expect(order).toEqual(["forget", "w/acme/workspace", "forget", "w/acme/workspace", "w/acme"]);
  await vi.advanceTimersByTimeAsync(WATCH_POLL_MS);
  expect(order.filter((k) => k === "w/acme")).toHaveLength(1);
});

it("does not look the workspace up outside a workspace's frame", async () => {
  live.destroy();
  live = new Live(new QueryClient(), ["org"]);
  live.watch(["workspace.renamed"]);
  await vi.advanceTimersByTimeAsync(WATCH_POLL_MS);
  expect(workspaceIds.idOf).not.toHaveBeenCalled();
});
