// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "../api/client";
import { pipelineQuery, pipelinesQuery, versionQuery } from "./queries";

afterEach(() => vi.restoreAllMocks());

const WS = "acme";
const ALL = { mine: false, deleted: false, q: "" };
const ONE = { id: "pl_1", name: "orders" };

/** Every read is answered with `now.status`, or with a pipeline while that is 200. */
function server() {
  const now = { status: 200 };
  const get = vi.spyOn(api, "GET").mockImplementation((async (path: string) => {
    if (now.status !== 200) throw new ApiError(now.status, { code: "x", message: "x", support_id: "s" });
    return { data: path.endsWith("/pipelines") ? { items: [ONE] } : ONE, response: new Response() };
  }) as never);
  return { now, get };
}
const settled = () => new Promise((done) => setTimeout(done, 20));

describe.each([403, 404])("a pipeline read before that now answers %i", (status) => {
  it("is taken away with its list and versions, also through a later 503, and is not asked for without end", async () => {
    const { now, get } = server();
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const one = new QueryObserver(client, pipelineQuery(WS, "pl_1"));
    const list = new InfiniteQueryObserver(client, pipelinesQuery(WS, ALL));
    const stop = [one.subscribe(() => undefined), list.subscribe(() => undefined)];
    await client.fetchQuery(versionQuery(WS, "pl_1", 3));
    await settled();
    expect(one.getCurrentResult().data).toEqual(ONE);
    expect(list.getCurrentResult().data?.pages).toHaveLength(1);

    now.status = status;
    get.mockClear();
    await one.refetch();
    await settled();
    expect(one.getCurrentResult().data).toBeUndefined();
    expect(one.getCurrentResult().error).toMatchObject({ status });
    expect(list.getCurrentResult().data).toBeUndefined();
    expect(client.getQueryData(versionQuery(WS, "pl_1", 3).queryKey)).toBeUndefined();
    expect(get.mock.calls.length).toBeLessThan(6);

    now.status = 503;
    await one.refetch();
    expect(one.getCurrentResult().data).toBeUndefined();
    for (const end of stop) end();
  });

  it("is refused to a save that reads it anew, not cancelled", async () => {
    const { now } = server();
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    await client.fetchQuery(pipelineQuery(WS, "pl_1"));
    now.status = status;
    await expect(client.fetchQuery({ ...pipelineQuery(WS, "pl_1"), staleTime: 0 })).rejects.toMatchObject({ status });
    await settled();
    expect(client.getQueryData(pipelineQuery(WS, "pl_1").queryKey)).toBeUndefined();
  });
});

it("another failure keeps what was read", async () => {
  const { now } = server();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  await client.fetchQuery(pipelineQuery(WS, "pl_1"));
  now.status = 503;
  await client.fetchQuery({ ...pipelineQuery(WS, "pl_1"), staleTime: 0 }).catch(() => undefined);
  expect(client.getQueryData(pipelineQuery(WS, "pl_1").queryKey)).toEqual(ONE);
});
