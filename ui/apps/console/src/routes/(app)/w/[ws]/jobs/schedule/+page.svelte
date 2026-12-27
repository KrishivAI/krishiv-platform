<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Schedule, `/w/{ws}/jobs/schedule`: the next 7 days of the jobs' scheduled runs (`GET …/jobs/fires`: the server's
     own computation, the console evaluates no cron), in the person's zone (their profile's,
     else the browser's). A calendar with a row for each hour that
     has a run; one day at a time on a screen too narrow for seven columns. One schedule's runs of a day are one entry.
     Paused jobs are greyed and say so, and a day on which the clocks change is marked. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { MediaQuery } from "svelte/reactivity";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as sm from "#lib/i18n/gen/jobs-schedule.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { lastRun, otherTriggers, runStateView } from "#lib/jobs/model.ts";
  import { jobsQuery } from "#lib/jobs/queries.ts";
  import { hourIn, weekBounds, weekHours, weekOf, type Planned, type WeekDay } from "#lib/jobs/schedule.ts";
  import { weekFiresQuery } from "#lib/jobs/week-query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  /** Pages of 1,000 runs read without being asked: a week of one job that runs every minute, and 1,900 more runs. */
  const READ_PAGES = 12;
  const ws = $derived(page.params.ws ?? "");
  const narrow = new MediaQuery("(max-width: 1023px)");
  const here = $derived(timeZone() ?? (Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });
  // The range moves at midnight only, so a passing minute asks nothing again.
  const today = $derived(weekBounds(now, here)[0] ?? now);
  const bounds = $derived(weekBounds(today, here));
  const iso = (t: number | undefined) => new Date(t ?? 0).toISOString();

  const fires = createInfiniteQuery(() => weekFiresQuery(ws, iso(bounds[0]), iso(bounds.at(-1))));
  // A job that runs every minute has ten pages of runs in a week: the page reads on by itself up to a limit, and
  // "Show later runs" raises it.
  let readPages = $state(READ_PAGES);
  $effect(() => {
    const pages = fires.data?.pages.length ?? 0;
    if (pages > 0 && pages < readPages && fires.hasNextPage && !fires.isFetching && !fires.isFetchNextPageError)
      void fires.fetchNextPage();
  });
  const read = $derived(fires.data?.pages.flatMap((p) => p.items) ?? []);
  const days = $derived(weekOf(read, bounds, now, fires.hasNextPage));
  const hourOf = $derived(hourIn(here));
  const hours = $derived(weekHours(days, hourOf));

  // The job list adds each job's last state and the triggers that are no schedule; the week shows without it.
  const jobs = createInfiniteQuery(() => jobsQuery(ws, false));
  const jobList = $derived(jobs.data?.pages.flatMap((p) => p.items) ?? []);
  const lastStates = $derived(new Map(jobList.map((j) => [j.id, lastRun(j)?.state])));
  const others = $derived(otherTriggers(jobList));

  const timeText = $derived(new Intl.DateTimeFormat(locale(), { timeZone: here, hour: "2-digit", minute: "2-digit" }));
  const hourText = $derived(new Intl.DateTimeFormat(locale(), { timeZone: "UTC", hour: "2-digit", minute: "2-digit" }));
  const dayText = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: here, weekday: "short", month: "short", day: "numeric" }),
  );
  const cutText = $derived(
    new Intl.DateTimeFormat(locale(), {
      timeZone: here,
      weekday: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    }),
  );
  const time = (at: string) => timeText.format(new Date(at));
  const hourLabel = (hour: number) => hourText.format(Date.UTC(2026, 0, 1, hour));

  // A narrow screen shows one day; the choice says how many runs each day has.
  let shownDay = $state(0);
  function dayCount(day: WeekDay): string {
    const count = day.planned.reduce((n, p) => n + p.count, 0);
    if (day.complete) return count === 0 ? sm.noneThatDay() : sm.dayRuns({ count });
    return count === 0 ? sm.notRead() : sm.dayRunsLeast({ count });
  }
</script>

{#snippet dayMarks(day: WeekDay)}
  {#if day.shift !== 0}
    <span class="k-badge k-badge--warn k-badge--nodot">{day.shift < 0 ? sm.clocksForward() : sm.clocksBack()}</span>
  {/if}
{/snippet}

{#snippet entry(p: Planned, day: WeekDay)}
  {@const state = lastStates.get(p.jobId)}
  <li class="jb-plan" class:jb-plan--paused={p.paused}>
    <span class="jb-plan-time">
      {#if p.count === 1}{time(p.at)}
      {:else if day.complete}{sm.times({ count: p.count, time: time(p.at) })}
      {:else}{sm.timesLeast({ count: p.count, time: time(p.at) })}{/if}
    </span>
    <a href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: p.jobId })}>
      {p.jobName}
    </a>
    {#if p.paused}<span class="k-badge">{sm.paused()}</span>{/if}
    {#if state}
      {@const v = runStateView(state)}
      <span class="jb-plan-last">
        <span class="jb-quiet">{sm.lastRun()}</span>
        <span class={badgeClass(v.tone)}>{v.word}</span>
      </span>
    {/if}
    {#if p.zone !== here}<span class="jb-quiet">{sm.zoneTime({ time: p.zoneTime, zone: p.zone })}</span>{/if}
    {#if p.movedFrom}
      <span class="jb-quiet">
        {p.count > 1 ? sm.movedOne({ time: p.movedFrom }) : sm.moved({ time: p.movedFrom })}
      </span>
    {/if}
    {#if p.firstOfTwo}<span class="jb-quiet">{p.count > 1 ? sm.firstOfTwoOne() : sm.firstOfTwo()}</span>{/if}
  </li>
{/snippet}

<svelte:head><title>{sm.title()} · {m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={sm.title()}
    back={{ href: resolve("/(app)/w/[ws]/jobs", { ws }), label: m.crumb() }}
    help={sm.range({ zone: here })}
  />

  {#if fires.isPending}
    <Loading lines={6} />
  {:else if fires.isError && read.length === 0}
    <ErrorState read error={fires.error} onRetry={() => fires.refetch()} />
  {:else if hours.length === 0 && !fires.hasNextPage}
    <Empty title={sm.emptyTitle()} body={sm.emptyBody()} icon="jobs">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs", { ws })}>{sm.allJobs()}</a>
      {/snippet}
    </Empty>
  {:else if narrow.current}
    <div class="jb-pick-day">
      <label for="jb-day">{sm.day()}</label>
      <span class="k-select-wrap">
        <select id="jb-day" class="k-select" bind:value={shownDay}>
          {#each days as day, i (day.start)}
            <option value={i}>
              {i === 0 ? sm.dayToday({ day: dayText.format(day.start) }) : dayText.format(day.start)}: {dayCount(day)}
            </option>
          {/each}
        </select>
        <Icon name="cd" small />
      </span>
    </div>
    {@const day = days[shownDay]}
    {#if day}
      <section class="jb-day" aria-labelledby="day-shown">
        <h2 id="day-shown">
          {dayText.format(day.start)}
          {@render dayMarks(day)}
        </h2>
        {#if day.planned.length > 0}
          <ul class="jb-plans">
            {#each day.planned as p (p.key)}{@render entry(p, day)}{/each}
          </ul>
        {:else}
          <p class="jb-quiet">{day.complete ? sm.noneThatDay() : sm.notRead()}</p>
        {/if}
      </section>
    {/if}
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={sm.calendarLabel()}>
      <table class="k-grid jb-week">
        <thead>
          <tr>
            <th class="jb-hour" scope="col">{sm.colHour()}</th>
            {#each days as day, i (day.start)}
              <th scope="col">
                <span>{dayText.format(day.start)}</span>
                {#if i === 0}<span class="jb-quiet">{sm.today()}</span>{/if}
                {@render dayMarks(day)}
                {#if !day.complete && day.planned.length === 0}<span class="jb-quiet">{sm.notRead()}</span>{/if}
              </th>
            {/each}
          </tr>
        </thead>
        <tbody>
          {#each hours as hour (hour)}
            <tr>
              <th class="jb-hour" scope="row">{hourLabel(hour)}</th>
              {#each days as day (day.start)}
                {@const planned = day.planned.filter((p) => hourOf(p.at) === hour)}
                <td>
                  {#if planned.length > 0}
                    <ul class="jb-plans">
                      {#each planned as p (p.key)}{@render entry(p, day)}{/each}
                    </ul>
                  {/if}
                </td>
              {/each}
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}

  {#if fires.hasNextPage && !fires.isFetchNextPageError}
    {@const last = read.at(-1)}
    <p class="k-callout jb-cut">
      {#if last}<span>{sm.cut({ time: cutText.format(new Date(last.fire_time)) })}</span>{/if}
      <button
        class="k-btn k-btn--sm"
        disabled={fires.isFetchingNextPage}
        onclick={() => (readPages = (fires.data?.pages.length ?? 0) + READ_PAGES)}
      >
        {sm.showLater()}
      </button>
    </p>
  {/if}
  {#if fires.isFetchNextPageError}<ErrorState read error={fires.error} onRetry={() => fires.fetchNextPage()} />{/if}
  {#if others > 0}
    <p class="jb-quiet">
      {jobs.hasNextPage ? sm.otherTriggersLeast({ count: others }) : sm.otherTriggers({ count: others })}
    </p>
  {/if}
</div>
