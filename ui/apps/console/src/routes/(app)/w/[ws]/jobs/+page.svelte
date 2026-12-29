<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Jobs, `/w/{ws}/jobs` (the server's `GET …/jobs`): the jobs the person may read,
     each with its last 10 runs as a strip, its last run, its next run (from `GET …/jobs/fires`) and its owner; the
     "Last run failed" and compute filters in the address, sent as `failing=` and `compute=`; and "Show more". -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { untrack } from "svelte";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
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
    type JobFilters,
  } from "#lib/jobs/model.ts";
  import { jobFiresQuery, jobsQuery } from "#lib/jobs/queries.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import { startedText } from "#lib/queries/live.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const filters = $derived(parseJobFilters(page.url.searchParams));
  const list = createInfiniteQuery(() => ({
    ...jobsQuery(ws, filters),
    // The rows stay while others of the same workspace are read.
    placeholderData: (before, query) => (query?.queryKey[1] === ws ? before : undefined),
  }));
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

  function show(next: JobFilters) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(resolve("/(app)/w/[ws]/jobs", { ws }) + jobFilterSearch(next), { replace: true, reset: false });
  }

  // The field runs ahead of the address while someone types; any other change of the address sets the field.
  let search = $state(untrack(() => filters.q));
  let asked = untrack(() => filters.q);
  const q = $derived(filters.q);
  const computeFilter = () => import("#lib/jobs/ComputeFilter.svelte");
  $effect(() => {
    if (q !== asked) search = asked = q;
  });
  $effect(() => {
    const text = search.trim();
    if (text === asked) return;
    const timer = setTimeout(() => {
      asked = text;
      show({ ...untrack(() => filters), q: text });
    }, 250);
    return () => clearTimeout(timer);
  });

  function clear() {
    // The field too: text typed a moment ago is not in the address yet, and would be asked for after this.
    search = asked = "";
    show({ q: "", failing: false, compute: "" });
  }

  /** The schedules in words, each with its time zone; a job with none has nothing here. */
  const schedule = (job: Job) =>
    (job.definition.triggers ?? [])
      .flatMap((trigger) =>
        trigger.kind === "cron"
          ? [em.summarySchedule({ when: repeatText(trigger.expression, loc), zone: trigger.time_zone })]
          : [],
      )
      .join("; ");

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

{#snippet newJob(look: string)}
  {#if canCreate}
    <a class={look} href={resolve("/(app)/w/[ws]/jobs/new", { ws })}>{m.newJob()}</a>
  {/if}
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} help={m.emptyBody()}>
    {#snippet actions()}
      <a class="k-btn" href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.projects()}</a>
      <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/schedule", { ws })}>{m.scheduleLink()}</a>
      {@render newJob("k-btn k-btn--primary")}
    {/snippet}
  </PageHead>

  <FilterRow
    label={m.filtersLabel()}
    bind:search
    searchLabel={m.searchLabel()}
    set={(filters.failing ? 1 : 0) + (filters.compute ? 1 : 0)}
  >
    <label class="k-filter">
      <input
        type="checkbox"
        checked={filters.failing}
        onchange={(e) => show({ ...filters, q: search.trim(), failing: e.currentTarget.checked })}
      />
      <span>{m.filterFailing()}</span>
    </label>
    <Lazy load={computeFilter}>
      {#snippet children(ComputeFilter)}
        <ComputeFilter
          {ws}
          value={filters.compute}
          onchange={(compute) => show({ ...filters, q: search.trim(), compute })}
        />
      {/snippet}
    </Lazy>
  </FilterRow>

  {#if list.isPending}
    <Loading lines={5} />
  {:else if list.isError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if shown.length === 0}
    {#if filters.failing || filters.compute || filters.q}
      <Empty
        title={filters.q || filters.compute ? m.noFoundTitle() : m.noMatchTitle()}
        body={filters.compute
          ? m.noFoundComputeBody()
          : !filters.q
            ? m.noMatchBody()
            : filters.failing
              ? m.noFoundFailingBody({ text: filters.q })
              : m.noFoundBody({ text: filters.q })}
        icon="search"
      >
        {#snippet actions()}
          <button class="k-btn" onclick={clear}>{m.clearFilters()}</button>
          {@render more()}
        {/snippet}
      </Empty>
    {:else}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="jobs">
        {#snippet actions()}{@render newJob("k-btn")}{/snippet}
      </Empty>
    {/if}
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--rows">
        <thead>
          <tr>
            <th>{m.colName()}</th>
            <th>{m.colLast()}</th>
            <th>{m.colNext()}</th>
            <th>{m.colRecent()}</th>
            <th class="c-opt wide">{m.colOwner()}</th>
          </tr>
        </thead>
        <tbody>
          {#each shown as job (job.id)}
            {@const runs = recentRuns(job)}
            {@const last = lastRun(job)}
            <tr>
              <td class="lead">
                <a class="jb-name" href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id })}>{job.name}</a>
                {#if job.paused}<span class="k-badge">{m.paused()}</span>{/if}
                {#if isManaged(job)}<span class="k-badge">{m.managed()}</span>{/if}
              </td>
              <td class="state">
                {#if last}
                  {@const v = runStateView(last.state)}
                  <span class={badgeClass(v.tone)}>{v.word}</span>
                  <span class="jb-quiet jb-wide">{time(last.queued_at)}</span>
                {:else}
                  <span class="jb-quiet">{m.noValue()}</span>
                {/if}
              </td>
              <td data-label={m.colNext()}>
                {nextText(job)}
                {#if schedule(job)}<span class="jb-quiet jb-schedule">{schedule(job)}</span>{/if}
              </td>
              <td class="jb-recent">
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
              <td class="c-opt wide">{principalText(job.owner)}</td>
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
