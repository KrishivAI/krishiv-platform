// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient } from "@tanstack/svelte-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { workspaceIds } from "./client";
import type { EventStream } from "./events";
import { Live } from "./live.svelte.ts";

type Options = ConstructorParameters<typeof EventStream>[0];
const streams = vi.hoisted(() => [] as unknown[]);

vi.mock("./events", () => ({
  EventStream: class {
    constructor(options: unknown) {
      streams.push(options);
    }
    start() {}
    stop() {}
    visibility() {}
  },
}));

let live: Live;
let order: string[];

beforeEach(async () => {
  const client = new QueryClient();
  live = new Live(client, "/api/v1/w/acme/events", ["w", "acme"], () => {});
  order = [];
  vi.spyOn(workspaceIds, "forget").mockImplementation(() => void order.push("forget"));
  vi.spyOn(client, "invalidateQueries").mockImplementation(async (filter) => {
    order.push(`invalidate ${(filter?.queryKey ?? []).join("/")}`);
  });
  live.watch(["workspace.renamed", "compute.state"]);
  await Promise.resolve(); // the stream opens in a microtask
});

afterEach(() => {
  live.destroy();
  streams.length = 0;
  vi.restoreAllMocks();
});

const opened = () => streams.at(-1) as Options;

it("a rename drops the held names, then everything under the root asks again on a new stream", async () => {
  opened().onEvent({ id: "1", type: "workspace.renamed", subject: { type: "workspace", id: "ws_1" } });
  expect(order).toEqual(["forget", "invalidate w/acme"]);
  await Promise.resolve();
  expect(streams).toHaveLength(2);
});

it("another subject's event keeps them", () => {
  opened().onEvent({ id: "1", type: "compute.state", subject: { type: "compute", id: "c1" } });
  expect(order).toEqual(["invalidate w/acme/compute"]);
});

it("a reload drops them too: a missed event may have been a rename", () => {
  opened().onReload();
  expect(order).toEqual(["forget", "invalidate w/acme"]);
});
