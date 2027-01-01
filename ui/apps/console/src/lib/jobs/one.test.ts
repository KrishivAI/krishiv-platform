// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { InfiniteQueryObserver, QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, expect, it, vi } from "vitest";
import { api, ApiError } from "../api/client";
import { jobKeys } from "./keys";
import type { Job } from "./model";
import { keepAnswer } from "./answer";
import { forgetOthers, jobQuery, readSaved } from "./one";
import { jobsQuery } from "./queries";

afterEach(() => vi.restoreAllMocks());

const WS = "acme";
const job = (id: string, name: string, version = 1) => ({ id, name, version }) as Job;
const refused = (status: number) => new ApiError(status, { code: "x", message: "x", support_id: "s" });
const key = (at: string) => jobKeys.job(WS, at);
const data = (client: QueryClient, at: string) => client.getQueryData(key(at));

/** The reads of single jobs, answered one by one in the order they were sent. */
function reads() {
  const waiting: { job: string; answer: (with_: Job | ApiError) => void }[] = [];
  vi.spyOn(api, "GET").mockImplementation(
    ((_: string, of: { params: { path: { job: string } } }) =>
      new Promise((done, fail) =>
        waiting.push({
          job: of.params.path.job,
          answer: (x) => (x instanceof ApiError ? fail(x) : done({ data: x, response: new Response() })),
        }),
      )) as never,
  );
  return waiting;
}
const settled = () => new Promise((done) => setTimeout(done, 5));

it("a cancelled read that answers 404 late leaves what a newer read says", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("job_1"), job("job_1", "a"), { updatedAt: 1 });
  void client.fetchQuery(jobQuery(WS, "job_1")).catch(() => undefined);
  const now = readSaved(client, WS, "job_1");
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  sent[1]?.answer(job("job_1", "b", 2));
  expect(await now).toMatchObject({ version: 2 });
  sent[0]?.answer(refused(404));
  await settled();
  expect(data(client, "job_1")).toMatchObject({ version: 2 });
  expect(client.getQueryState(key("job_1"))?.status).toBe("success");
});

it("a read that was not replaced takes the job away with its 404", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("job_1"), job("job_1", "a"));
  const now = readSaved(client, WS, "job_1");
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  sent[0]?.answer(refused(404));
  expect(await now).toBeUndefined();
  await settled();
  expect(data(client, "job_1")).toBeNull();
  expect(sent).toHaveLength(1);
});

it("after a save whose reading again fails, the job from before it is gone", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("job_1"), job("job_1", "a"));
  const now = readSaved(client, WS, "job_1");
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  sent[0]?.answer(refused(503));
  expect(await now).toBeUndefined();
  expect(data(client, "job_1")).toBeUndefined();
});

it("a changed job is forgotten at its other addresses; a page that shows one of them reads it again", async () => {
  const sent = reads();
  const client = new QueryClient();
  for (const [at, held] of [
    ["job_1", job("job_1", "new", 2)],
    ["old", job("job_1", "old")],
    ["new", job("job_2", "new")],
    ["shown", job("job_1", "shown")],
    ["other", job("job_3", "other")],
  ] as const)
    client.setQueryData(key(at), held);
  const watch = (at: string) =>
    new QueryObserver(client, { ...jobQuery(WS, at), staleTime: Infinity }).subscribe(() => undefined);
  const stop = [watch("shown"), watch("other")];
  void forgetOthers(client, WS, "job_1", "job_1");
  expect(data(client, "job_1")).toMatchObject({ version: 2 });
  // The new name was another job's a moment ago.
  for (const at of ["old", "new", "shown"]) expect(data(client, at)).toBeUndefined();
  expect(data(client, "other")).toMatchObject({ id: "job_3" });
  await settled();
  // "other" may be the changed job's name by now, so it is read again too, and shown meanwhile.
  expect(sent.map((s) => s.job)).toEqual(["shown", "other"]);
  for (const s of stop) s();
});

it("a read by the former name that was sent before the rename is sent again", async () => {
  const sent = reads();
  const client = new QueryClient();
  const stop = new QueryObserver(client, jobQuery(WS, "old")).subscribe(() => undefined);
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  void forgetOthers(client, WS, "job_1", "job_1");
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  sent[0]?.answer(job("job_1", "old"));
  await settled();
  expect(data(client, "old")).toBeUndefined();
  sent[1]?.answer(job("job_2", "old"));
  await vi.waitFor(() => expect(data(client, "old")).toMatchObject({ id: "job_2" }));
  stop();
});

it("a job that was gone stays gone when another one is changed, also after a late answer to an action on it", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("job_9"), null);
  await forgetOthers(client, WS, "job_1", "job_1");
  await keepAnswer(client, key("job_9"), job("job_9", "gone"));
  expect(data(client, "job_9")).toBeNull();
  expect(client.getQueryState(key("job_9"))?.isInvalidated).toBe(true);
  expect(sent).toHaveLength(0);
});

it("the answer to an action is put only over what was read of the same job", async () => {
  const client = new QueryClient();
  client.setQueryData(key("a"), job("job_1", "a"));
  client.setQueryData(key("b"), job("job_2", "b"));
  for (const at of ["a", "b", "unread"]) await keepAnswer(client, key(at), job("job_1", "a", 2));
  expect(data(client, "a")).toMatchObject({ version: 2 });
  expect(data(client, "b")).toMatchObject({ id: "job_2" });
  expect(data(client, "unread")).toBeUndefined();
});

it("a read that was sent before an action does not take away its answer", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("a"), job("job_1", "a"));
  const stop = new QueryObserver(client, { ...jobQuery(WS, "a"), staleTime: 0 }).subscribe(() => undefined);
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  void keepAnswer(client, key("a"), job("job_1", "a", 2));
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  sent[0]?.answer(job("job_1", "a", 1));
  await settled();
  expect(data(client, "a")).toMatchObject({ version: 2 });
  stop();
});

it("a job that is gone leaves every list read before, its runs too, and these are due to be read again", async () => {
  const sent = reads();
  const client = new QueryClient();
  const list = [...jobKeys.jobs(WS), { q: "" }];
  const runs = jobKeys.allRuns(WS, {});
  const home = ["w", WS, "run", "list", "home", "failed"];
  const pages = (...items: object[]) => ({ pages: [{ items }], pageParams: [undefined] });
  for (const [at, name] of [
    ["job_1", "a"],
    ["B", "b"],
  ] as const) {
    client.setQueryData(list, pages(job("job_1", "a"), job("job_2", "b"), job("job_3", "c")));
    client.setQueryData(runs, pages({ id: "run_1", job_id: "job_1" }, { id: "run_3", job_id: "job_3" }));
    client.setQueryData(jobKeys.jobFires(WS), { fires: [{ job_id: "job_1" }, { job_id: "job_3" }], complete: true });
    client.setQueryData(home, [
      { id: "run_1", job_id: "job_1" },
      { id: "run_3", job_id: "job_3" },
    ]);
    const read = client.fetchQuery(jobQuery(WS, at)).catch(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(1));
    sent.pop()?.answer(refused(404));
    await read;
    await vi.waitFor(() => expect(client.getQueryState(list)?.isInvalidated).toBe(true));
    const left = client.getQueryData<ReturnType<typeof pages>>(list)?.pages[0]?.items as Job[];
    expect(left.map((j) => j.name)).toEqual(["a", "b", "c"].filter((n) => n !== name));
    const ran = client.getQueryData<ReturnType<typeof pages>>(runs)?.pages[0]?.items;
    const rest = at === "job_1" ? 1 : 2;
    expect(ran).toHaveLength(rest);
    expect(client.getQueryData(home)).toHaveLength(rest);
    expect(client.getQueryData<{ fires: object[] }>(jobKeys.jobFires(WS))?.fires).toHaveLength(rest);
  }
});

it("a list's answer from before a job was gone does not bring it back, its first one neither", async () => {
  const sent = reads();
  const client = new QueryClient();
  const lists: { q: string; answer: (items: object[]) => void }[] = [];
  const watch = (q: string) =>
    new QueryObserver(client, {
      queryKey: [...jobKeys.jobs(WS), { q }],
      queryFn: () => new Promise<object[]>((answer) => lists.push({ q, answer })),
      staleTime: Infinity,
    }).subscribe(() => undefined);
  const list = (q: string) => client.getQueryData([...jobKeys.jobs(WS), { q }]);
  const stop = [watch("first"), watch("again"), watch("left")];
  await vi.waitFor(() => expect(lists).toHaveLength(3));
  lists[1]?.answer([job("job_1", "a"), job("job_2", "b")]);
  await vi.waitFor(() => expect(list("again")).toHaveLength(2));
  void client.invalidateQueries({ queryKey: [...jobKeys.jobs(WS), { q: "again" }] });
  await vi.waitFor(() => expect(lists).toHaveLength(4));
  // Its page is left while it is read.
  stop[2]?.();
  const read = client.fetchQuery(jobQuery(WS, "job_1")).catch(() => undefined);
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  sent[0]?.answer(refused(404));
  await read;
  await vi.waitFor(() => expect(lists.map((l) => l.q)).toEqual(["first", "again", "left", "again", "first", "again"]));
  for (const l of lists.slice(0, 4)) l.answer([job("job_1", "a"), job("job_2", "b")]);
  await settled();
  expect(list("first")).toBeUndefined();
  expect(list("again")).toEqual([job("job_2", "b")]);
  expect(list("left")).toBeUndefined();
  for (const l of lists.slice(4)) l.answer([job("job_2", "b")]);
  await vi.waitFor(() => expect(list("first")).toEqual([job("job_2", "b")]));
  for (const s of stop) s();
});

it("a 403 takes away all that was read of the workspace's jobs and runs, and is not asked for without end", async () => {
  const sent = reads();
  const client = new QueryClient();
  const others = [[...jobKeys.jobs(WS), { q: "" }], jobKeys.run(WS, "run_1"), jobKeys.jobFires(WS), key("job_2")];
  for (const at of others) client.setQueryData(at, { id: "x" });
  client.setQueryData(["w", "other", "run", "one", "run_1"], { id: "x" });
  client.setQueryData(key("job_1"), job("job_1", "a"), { updatedAt: 1 });
  // One beside it that the page shows too.
  const stop = new QueryObserver(client, { ...jobQuery(WS, "job_2"), staleTime: Infinity }).subscribe(() => undefined);
  void client.fetchQuery(jobQuery(WS, "job_1")).catch(() => undefined);
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  sent[0]?.answer(refused(403));
  await vi.waitFor(() => expect(sent).toHaveLength(2));
  expect(sent[1]?.job).toBe("job_2");
  // The one a page shows is refused, and not only forgotten.
  for (const at of others) expect(client.getQueryData(at) ?? undefined).toBeUndefined();
  expect(data(client, "job_2")).toBeNull();
  sent[1]?.answer(refused(403));
  await settled();
  expect([data(client, "job_1"), data(client, "job_2")]).toEqual([null, null]);
  expect(client.getQueryData(["w", "other", "run", "one", "run_1"])).toEqual({ id: "x" });
  expect(sent).toHaveLength(2);
  stop();
});

it("a list's 403 takes away the job that was read, once", async () => {
  const get = vi.spyOn(api, "GET").mockRejectedValue(refused(403));
  const client = new QueryClient();
  const list = { ...jobsQuery(WS), retry: false };
  client.setQueryData(list.queryKey, { pages: [{ items: [job("job_1", "a")] }], pageParams: [undefined] });
  client.setQueryData(key("job_1"), job("job_1", "a"));
  const stop = new InfiniteQueryObserver(client, list).subscribe(() => undefined);
  await client.refetchQueries({ queryKey: list.queryKey });
  await settled();
  expect(data(client, "job_1")).toBeUndefined();
  expect(client.getQueryData(list.queryKey)).toBeUndefined();
  const asked = get.mock.calls.length;
  await settled();
  expect(get.mock.calls).toHaveLength(asked);
  expect(asked).toBeLessThanOrEqual(3);
  stop();
});

it("a job that is gone, or refused, by one address is not kept by its other one", async () => {
  for (const status of [404, 403])
    for (const [gone, left, known] of [
      ["job_1", "nightly", false],
      ["Nightly", "job_1", false],
      ["old_name", "job_1", true],
    ] as const) {
      const sent = reads();
      const client = new QueryClient();
      client.setQueryData(key(left), job("job_1", "nightly"));
      client.setQueryData(key("other"), job("job_2", "other"));
      // By the name it had, only what was read there before tells which job it was.
      if (known) client.setQueryData(key(gone), job("job_1", "nightly"), { updatedAt: 1 });
      void client.fetchQuery(jobQuery(WS, gone)).catch(() => undefined);
      await vi.waitFor(() => expect(sent).toHaveLength(1));
      sent[0]?.answer(refused(status));
      await vi.waitFor(() => expect(data(client, left)).toBeUndefined());
      expect(data(client, gone)).toBeNull();
      if (status === 404) expect(data(client, "other")).toMatchObject({ id: "job_2" });
      else expect(data(client, "other")).toBeUndefined();
      vi.restoreAllMocks();
    }
});

it("the next 403 takes away what was read since the one before, and so does a list's first one", async () => {
  vi.spyOn(api, "GET").mockRejectedValue(refused(403));
  const client = new QueryClient();
  for (const read of [
    () => client.fetchQuery(jobQuery(WS, "job_1")),
    () => client.fetchQuery(jobQuery(WS, "job_1")),
    () => client.fetchInfiniteQuery({ ...jobsQuery(WS), retry: false }),
  ]) {
    client.setQueryData(key("job_2"), job("job_2", "b"));
    await read().catch(() => undefined);
    await vi.waitFor(() => expect(data(client, "job_2")).toBeUndefined());
  }
  expect(data(client, "job_1")).toBeNull();
});

it("a first read that is on its way when the job is gone, or refused, is sent anew", async () => {
  for (const status of [404, 403]) {
    const sent = reads();
    const client = new QueryClient();
    const stop = new QueryObserver(client, jobQuery(WS, "nightly")).subscribe(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(1));
    void client.fetchQuery(jobQuery(WS, "job_1")).catch(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(2));
    sent[1]?.answer(refused(status));
    await vi.waitFor(() => expect(sent).toHaveLength(3));
    sent[0]?.answer(job("job_1", "nightly"));
    await settled();
    expect(data(client, "nightly")).toBe(status === 403 ? null : undefined);
    sent[2]?.answer(refused(status));
    await settled();
    expect([data(client, "nightly"), data(client, "job_1")]).toEqual([null, null]);
    expect(sent).toHaveLength(3);
    stop();
    vi.restoreAllMocks();
  }
});

it("a list whose first read is refused takes away what a page shows, and does not hide it each time", async () => {
  const sent = reads();
  const client = new QueryClient();
  client.setQueryData(key("job_2"), job("job_2", "b"));
  const stop = new QueryObserver(client, { ...jobQuery(WS, "job_2"), staleTime: Infinity }).subscribe(() => undefined);
  const list = async (n: number) => {
    const read = client.fetchInfiniteQuery({ ...jobsQuery(WS), retry: false }).catch(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(n));
    sent[n - 1]?.answer(refused(403));
    await read;
    await vi.waitFor(() => expect(sent).toHaveLength(n + 1));
  };
  await list(1);
  expect(data(client, "job_2")).toBeNull();
  // This one may still be read: it is asked for again, and stays meanwhile.
  sent[1]?.answer(job("job_2", "b"));
  await vi.waitFor(() => expect(data(client, "job_2")).toMatchObject({ id: "job_2" }));
  await list(3);
  expect(data(client, "job_2")).toMatchObject({ id: "job_2" });
  sent[3]?.answer(refused(403));
  await vi.waitFor(() => expect(data(client, "job_2")).toBeNull());
  await settled();
  expect(sent).toHaveLength(4);
  stop();
});

it("what was asked for again after a list's second refusal goes when that read fails too", async () => {
  const sent = reads();
  const client = new QueryClient();
  const stop = new QueryObserver(client, { ...jobQuery(WS, "job_2"), staleTime: Infinity }).subscribe(() => undefined);
  await vi.waitFor(() => expect(sent).toHaveLength(1));
  const list = async (n: number) => {
    const read = client.fetchInfiniteQuery({ ...jobsQuery(WS), retry: false }).catch(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(n));
    sent[n - 1]?.answer(refused(403));
    await read;
    await vi.waitFor(() => expect(sent).toHaveLength(n + 1));
  };
  sent[0]?.answer(job("job_2", "b"));
  await vi.waitFor(() => expect(data(client, "job_2")).toBeTruthy());
  await list(2);
  sent[2]?.answer(job("job_2", "b"));
  await vi.waitFor(() => expect(data(client, "job_2")).toBeTruthy());
  // Another one that is shown is never answered: this one does not wait for it.
  client.setQueryData(key("job_3"), job("job_3", "c"));
  const queryFn = () => new Promise<never>(() => undefined);
  const other = new QueryObserver(client, { queryKey: key("job_3"), queryFn, staleTime: Infinity });
  const leave = other.subscribe(() => undefined);
  await list(4);
  expect(data(client, "job_2")).toBeTruthy();
  sent[4]?.answer(refused(503));
  await vi.waitFor(() => expect(data(client, "job_2")).toBeNull());
  await vi.waitFor(() => expect(sent).toHaveLength(6));
  sent[5]?.answer(refused(503));
  await settled();
  expect(data(client, "job_2")).toBeNull();
  expect(sent).toHaveLength(6);
  leave();
  stop();
});

it("two lists refused at once are each asked at most twice", async () => {
  const get = vi.spyOn(api, "GET").mockRejectedValue(refused(403));
  const client = new QueryClient();
  const stop = ["a", "b"].map((q) =>
    new InfiniteQueryObserver(client, {
      ...jobsQuery(WS, { q, failing: false, compute: "", mine: false }),
      retry: false,
    }).subscribe(() => undefined),
  );
  for (let i = 0; i < 5; i++) await settled();
  expect(get.mock.calls.length).toBeLessThanOrEqual(4);
  expect(client.isFetching()).toBe(0);
  for (const s of stop) s();
});

it("a job read again where it was refused before is not put back by an answer from before it was gone", async () => {
  for (const status of [404, 403]) {
    const sent = reads();
    const client = new QueryClient();
    client.setQueryData(key("nightly"), null, { updatedAt: 1 });
    const stop = new QueryObserver(client, jobQuery(WS, "nightly")).subscribe(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(1));
    void client.fetchQuery(jobQuery(WS, "job_1")).catch(() => undefined);
    await vi.waitFor(() => expect(sent).toHaveLength(2));
    sent[1]?.answer(refused(status));
    await vi.waitFor(() => expect(sent).toHaveLength(3));
    expect(sent[2]?.job).toBe("nightly");
    sent[0]?.answer(job("job_1", "nightly"));
    await settled();
    expect(data(client, "nightly")).toBeNull();
    sent[2]?.answer(refused(status));
    await settled();
    expect([data(client, "nightly"), data(client, "job_1")]).toEqual([null, null]);
    // Neither sends the other anew for good.
    expect(sent).toHaveLength(3);
    stop();
    vi.restoreAllMocks();
  }
});

it("another list's first 403 takes away what was read since the last one, also soon after", async () => {
  vi.spyOn(api, "GET").mockRejectedValue(refused(403));
  const client = new QueryClient();
  const list = (q: string) =>
    client
      .fetchInfiniteQuery({ ...jobsQuery(WS, { q, failing: false, compute: "", mine: false }), retry: false })
      .catch(() => undefined);
  for (const q of ["a", "b"]) {
    client.setQueryData(key("job_2"), job("job_2", "b"));
    // Shown by a page, and its refresh fails.
    const stop = new QueryObserver(client, {
      queryKey: key("job_2"),
      queryFn: () => Promise.reject(refused(503)),
      staleTime: Infinity,
      retry: false,
    }).subscribe(() => undefined);
    await list(q);
    await settled();
    expect(data(client, "job_2")).toBeNull();
    stop();
  }
});
