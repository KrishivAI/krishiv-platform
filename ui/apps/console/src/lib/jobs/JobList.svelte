<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The jobs of the workspace, and its pipelines, in the section beside one of them, the open one marked; a red dot
     says that the last run failed. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { untrack } from "svelte";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { WORKSPACE_PAGES } from "#lib/frame/menu.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as l from "#lib/i18n/gen/pipelines-page.ts";
  import { whileMoving } from "#lib/jobs/moving.ts";
  import { jobQuery } from "#lib/jobs/one.ts";
  import { jobsQuery } from "#lib/jobs/queries.ts";
  import { isFailing } from "#lib/jobs/row.ts";
  import { pipelinesQuery } from "#lib/pipelines/queries.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    current,
    pipelines = WORKSPACE_PAGES.has("pipelines"),
    failing = false,
  }: {
    ws: string;
    /** The open job's id or name, or the open pipeline's id. */
    current: string;
    /** Also the pipelines: beside a pipeline, and everywhere once the menu has them. */
    pipelines?: boolean;
    /** The open pipeline's last update failed. The list of pipelines does not say it of the others. */
    failing?: boolean;
  } = $props();

  const list = createInfiniteQuery(() => ({ ...jobsQuery(ws), refetchInterval: whileMoving }));
  // Only looked at, never asked for here: the page reads the job. One that may no longer be read (or is gone) leaves the
  // list at once, and the list is read again.
  const shown = createQuery(() => ({ ...jobQuery(ws, current), enabled: false }));
  const gone = $derived(shown.data === null);
  $effect(() => {
    if (gone) void untrack(() => list.refetch());
  });
  /** The key the server finds a name by (`names.rs`): an address in other capitals opens the same job. */
  const keyOf = (name: string) => name.normalize("NFC").toLowerCase().normalize("NFC");
  const isOpen = (job: { id: string; name: string }) => job.id === current || keyOf(job.name) === keyOf(current);
  const jobs = $derived((list.data?.pages.flatMap((p) => p.items) ?? []).filter((job) => !gone || !isOpen(job)));
  const flows = createInfiniteQuery(() => ({
    ...pipelinesQuery(ws, { mine: false, deleted: false, q: "" }),
    enabled: pipelines,
  }));
  const pipes = $derived(pipelines ? (flows.data?.pages.flatMap((p) => p.items) ?? []) : []);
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
    {#each pipes as pipeline (pipeline.id)}
      <li>
        <a
          href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: pipeline.id })}
          aria-current={pipeline.id === current ? "page" : undefined}
        >
          <Icon name="pipe" />
          <span class="jb-side-name">{pipeline.name}</span>
          {#if failing && pipeline.id === current}
            <span class="jb-dot"></span><span class="sr-only">, {l.lastFailed()}</span>
          {/if}
        </a>
      </li>
    {/each}
  </ul>
  {#if list.isError || list.hasNextPage}
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{m.backToList()}</a>
  {/if}
  {#if pipelines && (flows.isError || flows.hasNextPage)}
    <a href={resolve("/(app)/w/[ws]/pipelines", { ws })}>{l.allPipelines()}</a>
  {/if}
</nav>
