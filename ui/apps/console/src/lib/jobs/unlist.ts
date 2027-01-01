// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What a job or run that is gone leaves behind in the lists. Loaded only when a read says so (`orGone` in `one.ts`).
import type { Query, QueryClient } from "@tanstack/svelte-query";
import { jobKeys } from "#lib/jobs/keys.ts";
import { againGone } from "./refused.ts";
import type { Job } from "./model.ts";

export { forgetAll } from "./refused.ts";

/** The key the server finds a name by (`names.rs`): an address in other capitals opens the same job. */
export const nameKey = (name: string): string => name.normalize("NFC").toLowerCase().normalize("NFC");

type Listed = { id?: string; name?: string; job_id?: string };
/** Jobs, runs or fires as they are kept: pages of them, a list, or the job list's fires. */
type Kept = Listed[] | { pages: { items: Listed[] }[] } | { fires: Listed[] };

/** Takes a job or run that is gone, and a job's runs and fires, out of the lists read before, which are due to be read
 *  again: its name does not come back when that fails. `at` is its address, `id` what was read there. The same job
 *  read by its other address, its id or a name, is not shown from before either; one on its way for the first time may
 *  be that job, so it is sent anew. */
export async function unlist(client: QueryClient, ws: string, at: string, id: string | undefined): Promise<void> {
  againGone(client, jobKeys.eachJob(ws));
  void client.resetQueries({
    queryKey: jobKeys.eachJob(ws),
    predicate: (q) => {
      const job = q.state.data as Job | null | undefined;
      if (job === undefined) return q.state.fetchStatus !== "idle";
      return !!job && (job.id === at || job.id === id || nameKey(job.name) === nameKey(at));
    },
  });
  const others = (all: Listed[]) =>
    all.filter(
      (x) =>
        ![x.id, x.job_id].some((of) => of !== undefined && (of === at || of === id)) &&
        (x.name === undefined || nameKey(x.name) !== nameKey(at)),
    );
  // Jobs, runs and fires (`jobKeys`), and the home page's runs. A list on its way for the first time has nothing yet to
  // know it by: that is all but what is read on its own.
  const found = client.getQueryCache().findAll({
    queryKey: ["w", ws, "run"],
    predicate: (q) => {
      const kept = q.state.data as object | null | undefined;
      if (kept === undefined) return q.state.fetchStatus !== "idle" && !q.queryKey.slice(3, 5).includes("one");
      return !!kept && (Array.isArray(kept) || "pages" in kept || "fires" in kept);
    },
  });
  const lists = { predicate: (q: Query) => found.includes(q) };
  // An answer on its way may be from before it was gone.
  await client.cancelQueries(lists);
  client.setQueriesData<Kept>(lists, (now) => {
    if (!now) return now;
    if (Array.isArray(now)) return others(now);
    if ("fires" in now) return { ...now, fires: others(now.fires) };
    return { ...now, pages: now.pages.map((p) => ({ ...p, items: others(p.items) })) };
  });
  void client.invalidateQueries(lists);
}
