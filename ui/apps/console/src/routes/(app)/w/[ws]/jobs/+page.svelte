<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Jobs, `/w/{ws}/jobs` (the server's `GET …/jobs`): the jobs the person may read,
     each with its last 10 runs as a strip, its last run, its next run (from `GET …/jobs/fires`) and its owner; the
     "Last run failed" filter in the address, sent as `failing=`; and "Show more". -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { isManaged } from "#lib/jobs/managed.ts";
  import {
    firstFires,
    jobFilterSearch,
    lastRun,
    nextRun,
    parseJobFilters,
    principalText,
    recentLabel,
    recentRuns,
    runStateView,
    type Job,
  } from "#lib/jobs/model.ts";
  import { jobFiresQuery, jobsQuery } from "#lib/jobs/queries.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const filters = $derived(parseJobFilters(page.url.searchParams));
  const list = createInfiniteQuery(() => jobsQuery(ws, filters.failing));
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const fires = createQuery(() => jobFiresQuery(ws));
  const soonest = $derived(firstFires(fires.data?.fires ?? []));
  // As "+ New" does: only with the right, and only in a release whose engine runs a job.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canCreate = $derived(caps.data?.create.includes("job") ?? false);
  const nf = $derived(new Intl.NumberFormat(locale()));
  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  function setFailing(failing: boolean) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/jobs", { ws }) + jobFilterSearch({ failing }), { replace: true });
  }

  const time = (iso: string | null | undefined) => (iso ? startedText(iso, now, loc) : "");

  function nextText(job: Job): string {
    const next = nextRun(job, soonest.get(job.id), fires.data?.complete ?? false);
    if (next.kind === "at") return time(next.at);
    if (next.kind === "far") return m.nextFar();
    return next.kind === "none" ? m.noNext() : m.noValue();
  }
</script>

{#snippet more()}
  {#if list.hasNextPage}
    <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={() => list.fetchNextPage()}>
      {m.showMore()}
    </button>
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro({ ws })}</p>
    </div>
    <div class="actions">
      <a class="k-btn" href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.projects()}</a>
      <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/schedule", { ws })}>{m.scheduleLink()}</a>
      {#if canCreate}
        <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/jobs/new", { ws })}>{m.newJob()}</a>
      {/if}
    </div>
  </div>

  <div class="q-filters" role="group" aria-label={m.filtersLabel()}>
    <label class="c-filter jb-check">
      <input type="checkbox" checked={filters.failing} onchange={(e) => setFailing(e.currentTarget.checked)} />
      <span>{m.filterFailing()}</span>
    </label>
  </div>

  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if shown.length === 0}
    {#if filters.failing}
      <Empty title={m.noMatchTitle()} body={m.noMatchBody()} icon="search">
        {#snippet actions()}
          <button class="k-btn" onclick={() => setFailing(false)}>{m.clearFilters()}</button>
          {@render more()}
        {/snippet}
      </Empty>
    {:else}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="jobs" />
    {/if}
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colName()}</th>
            <th>{m.colRecent()}</th>
            <th>{m.colLast()}</th>
            <th class="c-opt">{m.colNext()}</th>
            <th class="c-opt">{m.colOwner()}</th>
          </tr>
        </thead>
        <tbody>
          {#each shown as job (job.id)}
            {@const runs = recentRuns(job)}
            {@const last = lastRun(job)}
            <tr>
              <td class="lead" data-label={m.colName()}>
                <a class="jb-name" href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id })}>{job.name}</a>
                {#if job.paused}<span class="k-badge">{m.paused()}</span>{/if}
                {#if isManaged(job)}<span class="k-badge">{m.managed()}</span>{/if}
              </td>
              <td data-label={m.colRecent()}>
                {#if runs.length === 0}
                  <!-- A server that does not send the runs yet says nothing about whether there were any. -->
                  <span class="jb-quiet">{job.recent_runs ? m.noRuns() : m.noValue()}</span>
                {:else}
                  <ol class="jb-strip" aria-label={recentLabel(runs)}>
                    {#each runs as r (r.id)}
                      {@const v = runStateView(r.state)}
                      <li
                        class="jb-dot jb-dot--{v.tone}"
                        title={m.runTitle({ state: v.word, time: time(r.queued_at) })}
                      ></li>
                    {/each}
                  </ol>
                {/if}
              </td>
              <td data-label={m.colLast()}>
                {#if last}
                  {@const v = runStateView(last.state)}
                  <span class={badgeClass(v.tone)}>{v.word}</span>
                  <span class="jb-quiet">{time(last.queued_at)}</span>
                {:else}
                  <span class="jb-quiet">{m.noValue()}</span>
                {/if}
              </td>
              <td class="c-opt" data-label={m.colNext()}>
                {nextText(job)}
              </td>
              <td class="c-opt" data-label={m.colOwner()}>{principalText(job.owner)}</td>
            </tr>
          {/each}
        </tbody>
      </table>
      <div class="k-grid-foot">
        <span>{m.shownLine({ shown: nf.format(shown.length) })}</span>
        {@render more()}
      </div>
    </div>
  {/if}
</div>
