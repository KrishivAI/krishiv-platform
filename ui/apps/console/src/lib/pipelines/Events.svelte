<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What the server noted of one run, newest first. The API lists the events of all runs of the pipeline together, so
     this reads older pages by itself until it has passed the time the run was asked for, up to `PAGES`. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/pipelines-flow.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import { detailOf, eventsOfRun, reaches, whyOf } from "./events.ts";
  import { eventText } from "./flow-text.ts";
  import { eventsQuery } from "./queries.ts";
  import { methodText } from "./refresh-text.ts";
  import type { PipelineRun } from "./runs.ts";

  let {
    ws,
    pipeline,
    run,
    busy,
  }: { ws: string; pipeline: string; run: Pick<PipelineRun, "id" | "queued_at">; busy: boolean } = $props();

  const PAGES = 5;
  const list = createInfiniteQuery(() => ({
    ...eventsQuery(ws, pipeline),
    refetchInterval: busy ? LIVE_POLL_MS : (false as const),
  }));
  const all = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const events = $derived(eventsOfRun(all, run.id));
  const complete = $derived(!list.hasNextPage || reaches(all, run.queued_at));
  const now = Date.now();

  $effect(() => {
    if (complete || list.isFetching || list.isError || (list.data?.pages.length ?? PAGES) >= PAGES) return;
    void list.fetchNextPage();
  });
  // The last events come with the end of the run, when the list is no longer read again.
  let wasBusy = false;
  $effect(() => {
    if (wasBusy && !busy) untrack(() => void list.refetch());
    wasBusy = busy;
  });
</script>

{#if list.isError && !list.isFetchNextPageError}
  <ErrorState error={list.error} onRetry={() => void list.refetch()} />
{:else if list.isPending}
  <Loading />
{:else}
  <div class="stack">
    {#if events.length === 0}
      <p class="help">{complete ? m.eventsNone() : m.eventsNoneYet()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex (a box that scrolls has to take the focus) -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.eventsLabel()}>
        <table class="k-grid k-grid--rows">
          <thead>
            <tr>
              <th scope="col">{m.colEvent()}</th>
              <th scope="col">{m.dataset()}</th>
              <th scope="col">{m.colTime()}</th>
              <th scope="col">{m.method()}</th>
              <th scope="col">{m.reason()}</th>
            </tr>
          </thead>
          <tbody>
            {#each events as event (event.id)}
              {@const method = detailOf(event, "method")}
              <tr>
                <td class="lead">{eventText(event)}</td>
                <td>{event.dataset ?? ""}</td>
                <td>{startedText(event.at, now, locale())}</td>
                <td>{method ? methodText(method) : ""}</td>
                <td>{detailOf(event, "error_class") ?? whyOf(event) ?? ""}</td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    {#if !complete}<More {list} label={m.older()} />{/if}
  </div>
{/if}
