<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The jobs of the workspace in the section beside a job, the open one marked; a red dot says that the last run
     failed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { untrack } from "svelte";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { whileMoving } from "#lib/jobs/moving.ts";
  import { jobQuery, jobsQuery } from "#lib/jobs/queries.ts";
  import { isFailing } from "#lib/jobs/row.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { ws, current }: { ws: string; /** The open job's id or name. */ current: string } = $props();

  const list = createInfiniteQuery(() => ({ ...jobsQuery(ws), refetchInterval: whileMoving }));
  // Only looked at, never asked for here: the page reads the job. One that may no longer be read (or is gone) leaves the
  // list at once, and the list is read again.
  const shown = createQuery(() => ({ ...jobQuery(ws, current), enabled: false }));
  const gone = $derived(shown.error instanceof ApiError && shown.error.status === 404);
  $effect(() => {
    if (gone) void untrack(() => list.refetch());
  });
  const isOpen = (job: { id: string; name: string }) => job.id === current || job.name === current;
  const jobs = $derived((list.data?.pages.flatMap((p) => p.items) ?? []).filter((job) => !gone || !isOpen(job)));
</script>

<nav class="k-links jb-side" aria-label={m.listLabel()}>
  <ul>
    {#each jobs as job (job.id)}
      <li>
        <a
          href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id })}
          aria-current={isOpen(job) ? "page" : undefined}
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
