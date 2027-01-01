<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When the query's job runs, as a link to that job. The job is read, so a schedule changed there is said as it is
     now; a job that is gone leaves the query free to be scheduled again. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ApiError, workspaceIds } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { jobQuery } from "#lib/jobs/one.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import type { Made } from "./scheduled.ts";

  let { ws, made, ongone }: { ws: string; made: Made; ongone: () => void } = $props();

  const job = createQuery(() => {
    // Taken now: a job found gone takes this link away, and its props with it, before the read has ended.
    const [name, id, own] = [ws, made.job, made.ws];
    const at = own ?? name;
    return {
      // Under the page's own name for the workspace, so what the job's pages change is read again here.
      queryKey: [...jobKeys.job(name, id), at],
      queryFn: async (of: Parameters<ReturnType<typeof jobQuery>["queryFn"]>[0]) => {
        // The address says the name as long as it is this workspace's.
        const named = async () => (await workspaceIds.idOf(name).catch(() => undefined)) === own;
        const read = await jobQuery(at, id)
          .queryFn(of)
          .catch(async (e: unknown) => {
            // What may no longer be read was read on the jobs' pages too: all of it, as a person who was taken out of the
            // workspace gets this same 404 for each of its jobs. What is still theirs is read anew. The pages keep it
            // under the address they had, the workspace's name or its id, so it goes from under each. A 403 has done so
            // already for the address that was read (`orGone`).
            if (e instanceof ApiError && (e.status === 404 || e.status === 403)) {
              const { client, queryKey } = of;
              const known = own ?? (await workspaceIds.idOf(name).catch(() => name));
              const { forgetAll } = await import("#lib/jobs/unlist.ts");
              const mine = [name, at, known].filter((address, i, each) => each.indexOf(address) === i);
              // Once this read has ended, as `orGone` does.
              setTimeout(() => {
                for (const address of mine)
                  if (e.status === 404 || address !== at) forgetAll(client, address, true, queryKey);
                // Another address may be an older name of this workspace, or another workspace: what no page shows goes,
                // and a page that is open there keeps what was typed in it.
                client.removeQueries({
                  type: "inactive",
                  predicate: ({ queryKey: [w, address, run], state }) =>
                    w === "w" && run === "run" && state.fetchStatus === "idle" && !mine.includes(address as string),
                });
              });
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
  const text = $derived.by(() => {
    if (!job.data) return repeatText(made.expression, locale());
    if (job.data.paused) return m.jobPaused();
    const expression = job.data.definition.triggers?.[0]?.expression;
    return expression ? repeatText(expression, locale()) : m.jobByHand();
  });
</script>

<a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws: job.data?.at ?? made.ws ?? ws, job: made.job })}>{text}</a>
