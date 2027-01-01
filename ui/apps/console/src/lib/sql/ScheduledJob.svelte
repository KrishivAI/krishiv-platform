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
    const at = made.ws ?? ws;
    return {
      // Under the page's own name for the workspace, so what the job's pages change is read again here.
      queryKey: [...jobKeys.job(ws, made.job), at],
      queryFn: async (of: Parameters<ReturnType<typeof jobQuery>["queryFn"]>[0]) => {
        const read = await jobQuery(at, made.job).queryFn(of);
        // The address says the name as long as it is this workspace's.
        const now = await workspaceIds.idOf(ws).catch(() => undefined);
        return read && { ...read, at: made.ws === undefined || now === made.ws ? ws : made.ws };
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
