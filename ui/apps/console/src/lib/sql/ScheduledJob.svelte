<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When the query's job runs, as a link to that job. The job is read, so a schedule changed there is said as it is
     now; a job that is gone leaves the query free to be scheduled again. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createQuery, useQueryClient, type Query } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ApiError, workspaceIds } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { jobQuery } from "#lib/jobs/one.ts";
  import type { Job } from "#lib/jobs/model.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import type { Made } from "./scheduled.ts";

  let { ws, made, ongone }: { ws: string; made: Made; ongone: () => void } = $props();

  // Taken once: the page shows each job with its own part. When the query is left or its job is gone, `made` is nothing
  // before this part is off the page, and a read that is told of something just then asks for these again.
  const { job: id, ws: own } = untrack(() => made);
  const job = createQuery(() => {
    const name = ws;
    const at = own ?? name;
    return {
      // Under the page's own name for the workspace, so what the job's pages change is read again here.
      queryKey: [...jobKeys.job(name, id), at],
      queryFn: async (of: Parameters<ReturnType<typeof jobQuery>["queryFn"]>[0]) => {
        // The address says the name as long as it is this workspace's.
        const named = async () => (await workspaceIds.idOf(name).catch(() => undefined)) === own;
        // Whose job is asked for: the name may be another workspace's when the answer comes.
        const asked = own ?? workspaceIds.idOf(name).catch(() => undefined);
        const read = await jobQuery(at, id)
          .queryFn(of)
          .catch((e: unknown) => {
            // What may no longer be read was read on the jobs' pages too. A 403 has taken it away already for the address
            // that was read (`orGone`).
            if (e instanceof ApiError && (e.status === 404 || e.status === 403)) {
              const { client, queryKey } = of;
              const done = e.status === 403 ? at : undefined;
              // Not waited for: this read has to end first, or it would be sent anew with the others.
              void Promise.all([asked, import("./job-gone.ts")])
                .then(([of, gone]) => () => {
                  gone.forgetJobsOf(client, of, queryKey, done);
                })
                // That part cannot be loaded: all of it is read anew.
                .catch(() => () => {
                  const run = ({ queryKey: [w, , part], state }: Query) =>
                    w === "w" && part === "run" && (state.data != null || state.fetchStatus !== "idle");
                  void client.resetQueries({ predicate: run });
                })
                .then((act) => setTimeout(act));
            }
            throw e;
          });
        return read && { ...read, at: own === undefined || (await named()) ? name : own };
      },
      retry: false,
      // The job's own page changes what it read under its own key, not this: it is read each time the query shows.
      gcTime: 0,
    };
  });
  $effect(() => {
    if (job.error instanceof ApiError && job.error.status === 404) ongone();
  });
  const client = useQueryClient();
  /** That page's address has the workspace's name, or its id when the link was followed before the first read. */
  const readLast = () =>
    [ws, own ?? ws]
      .map((at) => client.getQueryState<Job | null>(jobKeys.job(at, id)))
      .reduce((a, b) => ((b?.dataUpdatedAt ?? 0) > (a?.dataUpdatedAt ?? 0) ? b : a))?.data;
  const text = $derived.by(() => {
    // Until it is read, and when it cannot be: what the job's page read last.
    const now = job.data === undefined ? readLast() : job.data;
    if (!now) return repeatText(made.expression, locale());
    if (now.paused) return m.jobPaused();
    const expression = now.definition.triggers?.[0]?.expression;
    return expression ? repeatText(expression, locale()) : m.jobByHand();
  });
</script>

<a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws: job.data?.at ?? made.ws ?? ws, job: made.job })}>{text}</a>
