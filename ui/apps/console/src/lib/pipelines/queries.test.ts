// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";
import { api, ApiError } from "../api/client";
import { idAt, keepPipeline, pipelineQuery, pipelinesQuery, runQuery, versionQuery, versionsQuery } from "./queries";

// Loaded when a read is first refused: the tests wait for what it does, not for its loading.
beforeAll(() => import("./forget"));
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
const settled = () => new Promise((done) => setTimeout(done, 50));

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

it.each([403, 404])(
  "a first read on its way is sent anew after a %i, and a list's first one takes away what shows",
  async (status) => {
    const sent: { url: string; answer: (ok: boolean) => void }[] = [];
    vi.spyOn(api, "GET").mockImplementation(
      ((url: string) =>
        new Promise((done, fail) =>
          sent.push({
            url,
            answer: (ok) =>
              ok
                ? done({ data: ONE, response: new Response() })
                : fail(new ApiError(status, { code: "x", message: "x", support_id: "s" })),
          }),
        )) as never,
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(pipelineQuery(WS, "pl_2").queryKey, ONE);
    const stop = [
      new QueryObserver(client, pipelineQuery(WS, "pl_1")).subscribe(() => undefined),
      new QueryObserver(client, { ...pipelineQuery(WS, "pl_2"), staleTime: Infinity }).subscribe(() => undefined),
    ];
    const list = client.fetchInfiniteQuery(pipelinesQuery(WS, ALL)).catch(() => undefined);
    await settled();
    expect(sent).toHaveLength(2);
    sent[1]?.answer(false);
    await list;
    await settled();
    expect(client.getQueryData(pipelineQuery(WS, "pl_2").queryKey)).toBeUndefined();
    expect(sent).toHaveLength(4);
    sent[0]?.answer(true);
    await settled();
    expect(client.getQueryData(pipelineQuery(WS, "pl_1").queryKey)).toBeUndefined();
    sent[2]?.answer(false);
    await settled();
    // The other one's read is still on its way. A 403 is about that one too: once more, and then none.
    sent.at(-1)?.answer(false);
    await settled();
    expect(sent).toHaveLength(status === 403 ? 5 : 4);
    expect(client.isFetching()).toBe(0);
    for (const end of stop) end();
  },
);

describe("a pipeline that is gone", () => {
  const TWO = { id: "pl_2", name: "devices" };
  /** Each address is answered with what `now` has for it: a status, or an answer. */
  function setUp(first: Record<string, unknown> = {}) {
    const now: Record<string, unknown> = { pl_1: ONE, pl_2: TWO, list: { items: [ONE, TWO] }, ...first };
    const get = vi.spyOn(api, "GET").mockImplementation((async (
      path: string,
      init: { params: { path: { pipeline?: string } } },
    ) => {
      const { pipeline } = init.params.path;
      const part = path.split("{pipeline}")[1] ?? "";
      const answer = now[`${pipeline ?? "list"}${part}`] ?? { items: [] };
      if (typeof answer === "number") throw new ApiError(answer, { code: "x", message: "x", support_id: "s" });
      return { data: answer, response: new Response() };
    }) as never);
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const list = new InfiniteQueryObserver(client, pipelinesQuery(WS, ALL));
    const two = new QueryObserver(client, { ...pipelineQuery(WS, "pl_2"), staleTime: Infinity });
    const shown: unknown[] = [];
    const stop = [list.subscribe(() => undefined), two.subscribe((r) => shown.push(r.data))];
    const names = () => list.getCurrentResult().data?.pages.flatMap((p) => p.items.map((x) => x.name));
    return { now, get, client, two, shown, names, end: () => stop.forEach((f) => f()) };
  }

  it("leaves the lists also when it was never read before, and stays out while they cannot be read", async () => {
    const { now, client, names, end } = setUp();
    await settled();
    expect(names()).toEqual(["orders", "devices"]);
    now["pl_1"] = 404;
    now["list"] = 503;
    await client.fetchQuery(pipelineQuery(WS, "pl_1")).catch(() => undefined);
    await settled();
    expect(names()).toEqual(["devices"]);
    end();
  });

  it("leaves what is shown of another one as it is", async () => {
    const { now, client, two, shown, end } = setUp();
    await client.fetchQuery(pipelineQuery(WS, "pl_1"));
    await client.fetchInfiniteQuery(versionsQuery(WS, "pl_1"));
    await settled();
    shown.length = 0;
    now["pl_1"] = 404;
    await client.fetchQuery({ ...pipelineQuery(WS, "pl_1"), staleTime: 0 }).catch(() => undefined);
    await settled();
    expect(client.getQueryData(versionsQuery(WS, "pl_1").queryKey)).toBeUndefined();
    expect(two.getCurrentResult().data).toEqual(TWO);
    expect(shown).not.toContain(undefined);
    end();
  });

  it("is told from a part of it that is not there", async () => {
    const { now, get, client, two, shown, names, end } = setUp();
    await settled();
    shown.length = 0;
    now["pl_2/updates/{update}"] = 404;
    get.mockClear();
    await client.fetchQuery(runQuery(WS, "pl_2", "upd_9")).catch(() => undefined);
    await settled();
    expect(two.getCurrentResult().data).toEqual(TWO);
    expect(shown).toEqual([]);
    expect(names()).toEqual(["orders", "devices"]);
    // The run, and the pipeline's own read.
    expect(get).toHaveBeenCalledTimes(2);

    now["pl_2"] = 404;
    now["list"] = 503;
    await client.fetchQuery(runQuery(WS, "pl_2", "upd_9")).catch(() => undefined);
    await settled();
    expect(two.getCurrentResult().data).toBeUndefined();
    expect(names()).toEqual(["orders"]);
    end();
  });

  it.each([
    ["its name, read by its id too", "Orders", "pl_1"],
    ["its id, read by its name too", "pl_1", "ORDERS"],
  ])("goes at every address and from the lists: %s", async (_, at, other) => {
    const { now, client, two, shown, names, end } = setUp();
    now[at] = now[other] = ONE;
    await client.fetchQuery(pipelineQuery(WS, at));
    await client.fetchQuery(pipelineQuery(WS, other));
    await client.fetchQuery(versionQuery(WS, other, 3));
    await settled();
    shown.length = 0;
    now[at] = 404;
    now["list"] = 503;
    await client.fetchQuery({ ...pipelineQuery(WS, at), staleTime: 0 }).catch(() => undefined);
    await settled();
    expect(names()).toEqual(["devices"]);
    for (const read of [pipelineQuery(WS, at), pipelineQuery(WS, other), versionQuery(WS, other, 3)])
      expect(client.getQueryData(read.queryKey)).toBeUndefined();
    expect(two.getCurrentResult().data).toEqual(TWO);
    expect(shown).not.toContain(undefined);
    end();
  });

  it.each([
    ["known from a list", undefined],
    ["known from its name in other capitals", "ORDERS"],
  ])("goes with the versions read by its id when its name is gone: %s", async (_, known) => {
    const { now, client, names, end } = setUp(known ? { list: { items: [] }, [known]: ONE } : {});
    if (known) await client.fetchQuery(pipelineQuery(WS, known));
    await client.fetchQuery(versionQuery(WS, "pl_1", 3));
    await client.fetchQuery(versionQuery(WS, "pl_2", 3));
    await settled();
    expect(names()).toEqual(known ? [] : ["orders", "devices"]);
    now["orders"] = 404;
    now["list"] = 503;
    await client.fetchQuery(pipelineQuery(WS, "orders")).catch(() => undefined);
    await settled();
    expect(client.getQueryData(versionQuery(WS, "pl_1", 3).queryKey)).toBeUndefined();
    expect(client.getQueryData(versionQuery(WS, "pl_2", 3).queryKey)).toBeDefined();
    end();
  });

  it("leaves the lists also when another one is named list, and that one is no list", async () => {
    const { now, client, two, names, end } = setUp();
    await settled();
    client.setQueryData(pipelineQuery(WS, "list").queryKey, { id: "pl_3", name: "list" } as never);
    client.setQueryData(versionsQuery(WS, "list").queryKey, { pages: [{ items: [{ number: 1 }] }] } as never);
    now["pl_1"] = 404;
    now["list"] = 503;
    await client.fetchQuery(pipelineQuery(WS, "pl_1")).catch(() => undefined);
    await settled();
    expect(names()).toEqual(["devices"]);
    expect(client.getQueryData(versionsQuery(WS, "list").queryKey)).toBeDefined();
    // Its own 404 is about it alone.
    now["list"] = 404;
    await client.fetchQuery({ ...pipelineQuery(WS, "list"), staleTime: 0 }).catch(() => undefined);
    await settled();
    expect(client.getQueryData(versionsQuery(WS, "list").queryKey)).toBeUndefined();
    expect(two.getCurrentResult().data).toEqual(TWO);
    end();
  });

  it("does not stay when it cannot be read after a second 403 to a part that was never read", async () => {
    const { now, client, two, names, end } = setUp();
    await settled();
    now["pl_2/updates/{update}"] = 403;
    const part = () => client.fetchQuery(runQuery(WS, "pl_2", "upd_9")).catch(() => undefined);
    await part();
    await settled();
    await part();
    await settled();
    // Asked again where it stands, and still readable.
    expect(two.getCurrentResult().data).toEqual(TWO);
    expect(names()).toEqual(["orders", "devices"]);
    now["pl_2"] = now["list"] = 503;
    await part();
    await settled();
    expect(two.getCurrentResult().data).toBeUndefined();
    expect(names()).toBeUndefined();
    end();
  });

  it("does not stay after a second 403 while another read is not answered", async () => {
    const { now, get, client, two, names, end } = setUp();
    await settled();
    now["pl_2/updates/{update}"] = 403;
    const part = () => client.fetchQuery(runQuery(WS, "pl_2", "upd_9")).catch(() => undefined);
    await part();
    await settled();
    now["pl_2"] = 503;
    const answer = get.getMockImplementation() as unknown as (path: string, init: unknown) => Promise<unknown>;
    get.mockImplementation(((path: string, init: unknown) =>
      path.endsWith("/pipelines") ? new Promise(() => undefined) : answer(path, init)) as never);
    await part();
    await settled();
    expect(names()).toEqual(["orders", "devices"]);
    expect(two.getCurrentResult().data).toBeUndefined();
    end();
  });

  it.each([
    [403, undefined],
    [503, ["orders", "devices"]],
  ])("is not what a %i to its own read says, after a 404 to a part of it", async (status, left) => {
    const { now, client, two, names, end } = setUp();
    await client.fetchQuery(runQuery(WS, "pl_2", "upd_9"));
    await settled();
    now["pl_2/updates/{update}"] = 404;
    now["pl_2"] = status;
    now["list"] = 503;
    await client.fetchQuery({ ...runQuery(WS, "pl_2", "upd_9"), staleTime: 0 }).catch(() => undefined);
    await settled();
    expect(two.getCurrentResult().data).toBeUndefined();
    expect(names()).toEqual(left);
    end();
  });
});

it("the answer to a change is kept at every address the pipeline was read by, and at no other", () => {
  const client = new QueryClient();
  const TWO = { id: "pl_2", name: "devices" };
  const at = (address: string) => client.getQueryData(pipelineQuery(WS, address).queryKey);
  client.setQueryData(pipelineQuery(WS, "orders").queryKey, ONE as never);
  client.setQueryData(pipelineQuery(WS, "devices").queryKey, TWO as never);
  client.setQueryData(versionQuery(WS, "pl_1", 3).queryKey, { id: "pl_1" } as never);
  const now = { ...ONE, state: "paused" };
  keepPipeline(client, WS, now as never);
  expect([at("pl_1"), at("orders"), at("devices"), at("other")]).toEqual([now, now, TWO, undefined]);
  expect(client.getQueryData(versionQuery(WS, "pl_1", 3).queryKey)).toEqual({ id: "pl_1" });
});

it("a name the changed pipeline has no more is asked for again, its own addresses are not", async () => {
  const B = { id: "pl_2", name: "orders" };
  const get = vi.spyOn(api, "GET").mockResolvedValue({ data: B, response: new Response() } as never);
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30_000 } } });
  for (const address of ["orders", "orders_new", "orders_old"])
    client.setQueryData(pipelineQuery(WS, address).queryKey, ONE as never);
  const open = new QueryObserver(client, pipelineQuery(WS, "orders"));
  const close = open.subscribe(() => undefined);
  const now = { ...ONE, name: "orders_new" };
  keepPipeline(client, WS, now as never);
  // A page that is open there shows the change until then.
  expect(client.getQueryData(pipelineQuery(WS, "orders").queryKey)).toEqual(now);
  // Where none is open nothing is kept: the next read may fail.
  expect(client.getQueryData(pipelineQuery(WS, "orders_old").queryKey)).toBeUndefined();
  expect(await client.fetchQuery(pipelineQuery(WS, "orders_new"))).toEqual(now);
  expect(await client.fetchQuery(pipelineQuery(WS, "pl_1"))).toEqual(now);
  expect(get).not.toHaveBeenCalled();
  expect(await client.fetchQuery(pipelineQuery(WS, "orders"))).toEqual(B);
  close();
});

it("a version that comes without its files takes those of the others away, and of no other pipeline", async () => {
  const files = [{ path: "a.sql", content: "SELECT 1" }];
  vi.spyOn(api, "GET").mockResolvedValue({ data: { number: 3 }, response: new Response() } as never);
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: 30_000 } } });
  const newer = versionQuery(WS, "pl_1", 4).queryKey;
  const other = versionQuery(WS, "pl_2", 4).queryKey;
  for (const key of [newer, other]) client.setQueryData(key, { number: 4, files } as never);
  await client.fetchQuery(versionQuery(WS, "pl_1", 3));
  expect(client.getQueryData(newer)).toEqual({ number: 4, files: undefined });
  expect(client.getQueryState(newer)?.isInvalidated).toBe(true);
  expect(client.getQueryData(other)).toEqual({ number: 4, files });
});

describe("versions whose answers come in another order than the server gave them", () => {
  const files = [{ path: "a.sql", content: "SELECT 1" }];
  /** Every read waits until the test answers it, with the files or without. */
  function held() {
    const sent: ((withFiles: boolean | 503) => Promise<unknown>)[] = [];
    vi.spyOn(api, "GET").mockImplementation(
      ((_: string, { params }: { params: { path: { number: string } } }) =>
        new Promise((done, fail) =>
          sent.push((withFiles) => {
            if (withFiles === 503) fail(new ApiError(503, undefined));
            const data = { number: Number(params.path.number), ...(withFiles ? { files } : {}) };
            done({ data, response: new Response() });
            return settled();
          }),
        )) as never,
    );
    const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: 30_000 } } });
    return { sent, client, at: (n: number) => client.getQueryData(versionQuery(WS, "pl_1", n).queryKey) };
  }

  it("files that were on their way when another answer withheld them are not kept", async () => {
    const { sent, client, at } = held();
    const late = client.fetchQuery(versionQuery(WS, "pl_1", 4));
    void client.fetchQuery(versionQuery(WS, "pl_1", 3));
    await sent[1]?.(false);
    await sent[0]?.(true);
    expect(at(4)).toBeUndefined();
    expect(sent).toHaveLength(3);
    await sent[2]?.(false);
    expect(await late).toEqual({ number: 4 });
    expect(at(4)).toEqual({ number: 4 });
  });

  it("a late answer without files takes none away that were read after it was asked for", async () => {
    const { sent, client, at } = held();
    const late = client.fetchQuery(versionQuery(WS, "pl_1", 3));
    void client.fetchQuery(versionQuery(WS, "pl_1", 4));
    await sent[1]?.(true);
    await sent[0]?.(false);
    expect(at(4)).toEqual({ number: 4, files });
    await sent[2]?.(true);
    expect(await late).toEqual({ number: 3, files });
    expect(at(4)).toEqual({ number: 4, files });
    expect(sent).toHaveLength(3);
  });

  it("a late answer without files counts when the one asked for in its place fails", async () => {
    const { sent, client, at } = held();
    const late = client.fetchQuery(versionQuery(WS, "pl_1", 3)).catch(() => "failed");
    void client.fetchQuery(versionQuery(WS, "pl_1", 4));
    await sent[1]?.(true);
    await sent[0]?.(false);
    await sent[2]?.(503);
    expect(await late).toBe("failed");
    expect(at(4)).toEqual({ number: 4, files: undefined });
  });

  it("a failed one takes no files away that were asked for after the answer without them", async () => {
    const { sent, client, at } = held();
    const late = client.fetchQuery(versionQuery(WS, "pl_1", 3)).catch(() => "failed");
    void client.fetchQuery(versionQuery(WS, "pl_1", 4));
    // On its way all the time: it comes last and says nothing newer.
    void client.fetchQuery(versionQuery(WS, "pl_1", 6));
    await sent[1]?.(true);
    await sent[0]?.(false);
    void client.fetchQuery(versionQuery(WS, "pl_1", 5));
    await sent[4]?.(true);
    await sent[2]?.(true);
    await sent[3]?.(503);
    expect(await late).toBe("failed");
    for (const number of [4, 5, 6]) expect(at(number)).toEqual({ number, files });
  });

  it("one asked for after the other was answered counts at once", async () => {
    const { sent, client, at } = held();
    void client.fetchQuery(versionQuery(WS, "pl_1", 4));
    await sent[0]?.(true);
    void client.fetchQuery(versionQuery(WS, "pl_1", 3));
    await sent[1]?.(false);
    expect(at(4)).toEqual({ number: 4, files: undefined });
    expect(sent).toHaveLength(2);
  });
});

it("a pipeline is known by what was read at its address, or by an address that is an id", () => {
  const id = "pl_01jde6x3rgf8xsrbaebxn7q37a";
  expect(idAt("orders", undefined)).toBeUndefined();
  expect(idAt("orders", { id })).toBe(id);
  expect(idAt(id, undefined)).toBe(id);
  // A name may look nearly like one.
  for (const name of ["pl_orders", id.toUpperCase(), `${id}0`, `x${id}`]) expect(idAt(name, undefined)).toBeUndefined();
});
