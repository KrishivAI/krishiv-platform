// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { QueryClient, QueryObserver } from "@tanstack/svelte-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { workspaceIds } from "#lib/api/client.ts";
import { jobKeys } from "#lib/jobs/keys.ts";
import { forgetJobsOf } from "./job-gone.ts";

const OURS = "ws_01jde6x3rgf8xsrbaebxn7q37a";
const THEIRS = "ws_01jde6x3rgf8xsrbaebxn7q37c";
const REFUSED = ["w", "x", "run", "job", "one", "job_1", "x"];
const clients: QueryClient[] = [];

/** A client where a page shows the job that was read at `/w/acme`, or had shown it; each later read stays on its way. */
function opened(readAt: number, { shown = true } = {}) {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } });
  clients.push(client);
  client.mount();
  const queryKey = jobKeys.job("acme", "job_2");
  client.setQueryData(queryKey, { id: "job_2", name: "nightly" }, { updatedAt: readAt });
  const queryFn = vi.fn(() => new Promise<never>(() => undefined));
  if (shown) new QueryObserver(client, { queryKey, queryFn }).subscribe(() => undefined);
  return { client, queryFn, now: () => client.getQueryData(queryKey) };
}
const whose = (held: { id: string; since: number } | undefined) => vi.spyOn(workspaceIds, "held").mockReturnValue(held);

afterEach(() => {
  vi.restoreAllMocks();
  for (const client of clients.splice(0)) client.clear();
});

describe("a query's job that is gone", () => {
  it.each([
    ["this workspace's", { id: OURS, since: 5 }],
    ["nobody's by the last list", undefined],
  ])("hides a job open under a name that is %s", (_, held) => {
    whose(held);
    const page = opened(10);
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toBeNull();
    expect(page.queryFn).toHaveBeenCalledTimes(1);
  });

  it("hides a job that was read before its workspace's name became another's", () => {
    whose({ id: THEIRS, since: 20 });
    const page = opened(10);
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toBeUndefined();
    expect(page.queryFn).toHaveBeenCalledTimes(1);
  });

  it("keeps another workspace's open job on the page while it is read again", () => {
    whose({ id: THEIRS, since: 5 });
    const page = opened(10);
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toMatchObject({ id: "job_2" });
    expect(page.queryFn).toHaveBeenCalledTimes(1);
  });

  it("drops what no page shows, whosever the name is", () => {
    whose({ id: THEIRS, since: 5 });
    const page = opened(10, { shown: false });
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toBeUndefined();
  });
});
