// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { InfiniteQueryObserver, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "./api/client";
import { makeQueryClient } from "./frame-query";
import { READ_AGAIN_MS, readAgain } from "./read-again";

const err = (status: number, wait?: number) =>
  new ApiError(status, { code: "x", message: "x", support_id: "s-1" }, wait);

describe("a read that failed", () => {
  let visible = "visible";
  let ends: (() => void)[] = [];
  beforeEach(() => {
    vi.useFakeTimers();
    visible = "visible";
    vi.stubGlobal("document", {
      get visibilityState() {
        return visible;
      },
    });
  });
  afterEach(() => {
    for (const end of ends) end();
    ends = [];
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  /** A page that watches one read; `fn` answers it. `states` is what the page showed. */
  async function watch(fn: () => unknown, more: object = {}, client = makeQueryClient()) {
    const states: string[] = [];
    const read = vi.fn(async () => fn());
    const observer = new QueryObserver(client, { queryKey: ["a"], queryFn: read, retryDelay: 1, ...more });
    const leave = observer.subscribe((r) => states.push(r.status));
    ends.push(leave, readAgain(client));
    await vi.advanceTimersByTimeAsync(100);
    return { client, read, states, observer, leave };
  }
  const later = (rounds = 1) => vi.advanceTimersByTimeAsync(rounds * READ_AGAIN_MS);

  it("is tried every 15 seconds, and the page changes only when the answer is there", async () => {
    let down = true;
    const { read, states, observer } = await watch(() => {
      if (down) throw err(503);
      return "rows";
    });
    expect(observer.getCurrentResult().status).toBe("error");
    const [calls, shown] = [read.mock.calls.length, states.length];
    await later(2);
    expect(read).toHaveBeenCalledTimes(calls + 2);
    expect(states).toHaveLength(shown);
    down = false;
    await later();
    expect(observer.getCurrentResult().data).toBe("rows");
    const done = read.mock.calls.length;
    await later(4);
    expect(read).toHaveBeenCalledTimes(done);
  });

  it("is tried after a network error, page by page for a list", async () => {
    let down = true;
    const client = makeQueryClient();
    const params: unknown[] = [];
    const observer = new InfiniteQueryObserver(client, {
      queryKey: ["list"],
      queryFn: async ({ pageParam }) => {
        params.push(pageParam);
        if (down) throw new TypeError("Failed to fetch");
        return "page";
      },
      initialPageParam: 1,
      getNextPageParam: () => undefined,
      retryDelay: 1,
    });
    ends.push(
      observer.subscribe(() => {}),
      readAgain(client),
    );
    await vi.advanceTimersByTimeAsync(100);
    down = false;
    await later();
    expect(observer.getCurrentResult().data?.pages).toEqual(["page"]);
    expect(new Set(params)).toEqual(new Set([1]));
  });

  it("is left alone when the answer was a refusal", async () => {
    const { read } = await watch(() => Promise.reject(err(403)));
    await later(3);
    expect(read).toHaveBeenCalledOnce();
  });

  it("is left alone when a try starts work or is recorded", async () => {
    const { read } = await watch(() => Promise.reject(err(500)), { refetchOnReconnect: false, retry: false });
    await later(3);
    expect(read).toHaveBeenCalledOnce();
  });

  it("is left alone in a hidden tab, and once the page is left", async () => {
    const { read, leave } = await watch(() => Promise.reject(err(500)));
    const calls = read.mock.calls.length;
    visible = "hidden";
    await later(3);
    expect(read).toHaveBeenCalledTimes(calls);
    visible = "visible";
    await later();
    expect(read).toHaveBeenCalledTimes(calls + 1);
    leave();
    await later(3);
    expect(read).toHaveBeenCalledTimes(calls + 1);
  });

  it("waits as long as the server asked", async () => {
    const { read } = await watch(() => Promise.reject(err(503, 40)));
    const calls = read.mock.calls.length;
    await later(2);
    expect(read).toHaveBeenCalledTimes(calls);
    await later();
    expect(read).toHaveBeenCalledTimes(calls + 1);
  });

  it("shows another kind of answer that comes instead", async () => {
    let status = 500;
    const { observer } = await watch(() => Promise.reject(err(status)));
    status = 404;
    await later();
    expect(observer.getCurrentResult().error).toMatchObject({ status: 404 });
  });

  it.each([403, 404])("shows a %i to a read that takes away what was there", async (status) => {
    let error = err(503);
    const client = makeQueryClient();
    const { read, observer } = await watch(
      () => {
        if (error.status === status) client.setQueryData(["a"], null);
        throw error;
      },
      {},
      client,
    );
    error = err(status);
    const calls = read.mock.calls.length;
    await later();
    expect(observer.getCurrentResult()).toMatchObject({ status: "error", data: null, error: { status } });
    await later(3);
    expect(read).toHaveBeenCalledTimes(calls + 1);
  });

  it("asks no second time when the session is over, and says so at once", async () => {
    const [out, step] = [vi.fn(), vi.fn()];
    let error = err(503);
    const { read, observer } = await watch(() => Promise.reject(error), {}, makeQueryClient(out, step));
    const calls = read.mock.calls.length;
    error = err(401);
    await later();
    expect(read).toHaveBeenCalledTimes(calls + 1);
    expect(out).toHaveBeenCalledOnce();
    expect(observer.getCurrentResult().error).toMatchObject({ status: 401 });
    await later(3);
    expect(read).toHaveBeenCalledTimes(calls + 1);
  });

  it("asks for the second step when that is what the server wants", async () => {
    const [out, step] = [vi.fn(), vi.fn()];
    let error = err(500);
    await watch(() => Promise.reject(error), {}, makeQueryClient(out, step));
    error = new ApiError(403, { code: "second_factor_required", message: "x", support_id: "s-1" });
    await later();
    expect(step).toHaveBeenCalledOnce();
    expect(out).not.toHaveBeenCalled();
  });

  it.each([503, 429])("waits as long as a later answer asked (%i)", async (status) => {
    let error = err(503);
    const { read, states } = await watch(() => Promise.reject(error));
    const [calls, shown] = [read.mock.calls.length, states.length];
    error = err(status, 40);
    await later();
    expect(read).toHaveBeenCalledTimes(calls + 1);
    await later(2);
    expect(read).toHaveBeenCalledTimes(calls + 1);
    await later();
    expect(read).toHaveBeenCalledTimes(calls + 2);
    expect(states).toHaveLength(shown);
  });

  it("keeps saying that the next page of a list failed", async () => {
    const client = makeQueryClient();
    const params: unknown[] = [];
    const observer = new InfiniteQueryObserver(client, {
      queryKey: ["list"],
      queryFn: async ({ pageParam }) => {
        params.push(pageParam);
        if (pageParam === 2) throw err(503);
        return "page";
      },
      initialPageParam: 1,
      getNextPageParam: () => 2,
      retry: false,
    });
    ends.push(
      observer.subscribe(() => {}),
      readAgain(client),
    );
    await vi.advanceTimersByTimeAsync(100);
    await observer.fetchNextPage();
    await later(3);
    expect(params).toEqual([1, 2]);
    expect(observer.getCurrentResult().isFetchNextPageError).toBe(true);
  });
});
