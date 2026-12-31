<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When the query's job runs, as a link to that job. The job is read, so a schedule changed there is said as it is
     now; a job that is gone leaves the query free to be scheduled again. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql-save.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { jobQuery } from "#lib/jobs/queries.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import type { Made } from "./scheduled.ts";

  let { ws, made, ongone }: { ws: string; made: Made; ongone: () => void } = $props();

  const job = createQuery(() => jobQuery(ws, made.job));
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

<a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: made.job })}>{text}</a>
