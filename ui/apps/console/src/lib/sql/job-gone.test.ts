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

/** A client where a page shows the job that was read at `/w/<ws>`, or had shown it; each later read stays on its way. */
function opened(ws: string, { shown = true } = {}) {
  const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity, retry: false } } });
  clients.push(client);
  client.mount();
  const queryKey = jobKeys.job(ws, "job_2");
  client.setQueryData(queryKey, { id: "job_2", name: "nightly" });
  const queryFn = vi.fn(() => new Promise<never>(() => undefined));
  if (shown) new QueryObserver(client, { queryKey, queryFn }).subscribe(() => undefined);
  return { client, queryFn, now: () => client.getQueryData(queryKey) };
}
/** The workspaces that the name `acme` has stood for; an id is its own. */
const acmeWas = (...was: string[]) =>
  vi.spyOn(workspaceIds, "stoodFor").mockImplementation((ws, id) => ws === id || (ws === "acme" && was.includes(id)));

afterEach(() => {
  vi.restoreAllMocks();
  for (const client of clients.splice(0)) client.clear();
});

describe("a query's job that is gone", () => {
  // `null`, not `undefined`: the job's editor keeps its form for a read that was only started anew.
  it.each([
    ["by the workspace's name", "acme", [OURS]],
    ["by its name that is another workspace's by now, whenever the answer came", "acme", [OURS, THEIRS]],
    ["by its id", OURS, []],
  ])("hides an open job that was read %s", (_, ws, was) => {
    acmeWas(...was);
    const page = opened(ws);
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toBeNull();
    expect(page.queryFn).toHaveBeenCalledTimes(1);
  });

  it.each([
    ["by its name", "acme"],
    ["by its id", THEIRS],
  ])("neither hides nor reads again another workspace's open job, read %s", (_, ws) => {
    acmeWas(THEIRS);
    const page = opened(ws);
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toMatchObject({ id: "job_2" });
    expect(page.queryFn).not.toHaveBeenCalled();
  });

  it("hides all of it when it could not be learnt whose the job was", () => {
    acmeWas(THEIRS);
    const page = opened("acme");
    forgetJobsOf(page.client, undefined, REFUSED, undefined);
    expect(page.now()).toBeNull();
  });

  it("drops what no page shows", () => {
    acmeWas(OURS, THEIRS);
    const page = opened("acme", { shown: false });
    forgetJobsOf(page.client, OURS, REFUSED, undefined);
    expect(page.now()).toBeUndefined();
  });

  it("leaves out the address that was forgotten already", () => {
    acmeWas(OURS);
    const page = opened("acme");
    forgetJobsOf(page.client, OURS, REFUSED, "acme");
    expect(page.now()).toMatchObject({ id: "job_2" });
  });
});
