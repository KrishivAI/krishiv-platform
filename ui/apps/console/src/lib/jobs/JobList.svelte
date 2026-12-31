<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The jobs of the workspace in the section beside a job, the open one marked; a red dot says that the last run
     failed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { whileMoving } from "#lib/jobs/moving.ts";
  import { jobsQuery } from "#lib/jobs/queries.ts";
  import { isFailing } from "#lib/jobs/row.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { ws, current }: { ws: string; /** The open job's id or name. */ current: string } = $props();

  const list = createInfiniteQuery(() => ({ ...jobsQuery(ws), refetchInterval: whileMoving }));
  const jobs = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
</script>

<nav class="k-links jb-side" aria-label={m.listLabel()}>
  <ul>
    {#each jobs as job (job.id)}
      <li>
        <a
          href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id })}
          aria-current={job.id === current || job.name === current ? "page" : undefined}
        >
          <Icon name="jobs" />
          <span class="jb-side-name">{job.name}</span>
          {#if isFailing(job)}<span class="jb-dot"></span><span class="sr-only">, {m.lastFailed()}</span>{/if}
        </a>
      </li>
    {/each}
  </ul>
  {#if list.isError || list.hasNextPage}
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.backToList()}</a>
  {/if}
</nav>
