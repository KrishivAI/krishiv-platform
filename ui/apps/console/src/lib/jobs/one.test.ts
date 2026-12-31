// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, expect, it, vi } from "vitest";
import { api, ApiError } from "../api/client";
import { jobKeys } from "./keys";
import type { Job } from "./model";
import { forgetOthers, jobQuery, readSaved } from "./one";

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
  expect(sent.map((s) => s.job)).toEqual(["shown"]);
  for (const s of stop) s();
});
