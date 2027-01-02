<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The rows of one tab of Activity: what waits for the person, what runs now, then by day. "Find" looks at the rows
     that were read; "Show more" reads older ones. -->
<script lang="ts">
  import "./activity.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import NotNotified from "#lib/alerts/NotNotified.svelte";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/activity.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { runStateView, triggerKindText } from "#lib/jobs/model.ts";
  import { dayText, daysFrom } from "#lib/jobs/when.ts";
  import { sourceWord, stateView, timeWord } from "#lib/queries/model.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { activityReads } from "./reads.svelte.ts";
  import { endText, find, lettersIn, rowKey, sectionsOf, startOf, type Row, type Section } from "./rows.ts";
  import { asked, filtersOn, type ActivityTab, type Opened } from "./tabs.ts";

  let {
    ws,
    tab,
    kinds,
    phone,
    open,
    onopen,
  }: {
    ws: string;
    tab: ActivityTab;
    /** The kinds of rows the tab lists. */
    kinds: readonly ActivityTab[];
    phone: boolean;
    open: Opened | undefined;
    onopen: (o: Opened) => unknown;
  } = $props();

  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  // Without a report the server decides; it narrows the list to what the person may see.
  const everyone = $derived(isNotServed(caps.error) || (caps.data?.monitor?.length ?? 0) > 0);
  const params = $derived(page.url.searchParams);
  const ask = $derived(asked(tab, params, everyone));
  const on = $derived(filtersOn(tab, params, ask));

  let now = $state(Date.now());
  const reads = activityReads(() => ({ ws, tab, kinds, asked: ask, now }));
  const moving = $derived(reads.rows.some((r) => r.now));
  $effect(() => {
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), moving ? 1000 : 60_000);
    return () => clearInterval(timer);
  });

  let search = $state("");
  let onlyProblems = $state(false);
  const finding = $derived(!phone && (search.trim() !== "" || onlyProblems));
  let width = $state(0);
  const most = $derived(lettersIn(width));
  const found = $derived(finding ? find(reads.rows, search, onlyProblems) : reads.rows);
  const sections = $derived(sectionsOf(found, now, reads.from));

  const filterText = (param: string): string => {
    const q = ask.queries;
    switch (param) {
      case "status":
        return stateView(q.status).word;
      case "compute":
        return q.compute;
      case "source":
        return q.source && sourceWord(q.source);
      case "reported":
        return q.reported === "compute" ? m.byCompute() : m.byPlatform();
      case "time":
        return timeWord(q.time);
      case "state":
        return ask.run.state ? runStateView(ask.run.state).word : "";
      case "trigger":
        return ask.run.trigger ? triggerKindText(ask.run.trigger) : "";
      default:
        return m.onlyMine();
    }
  };
  function without(names: readonly string[]) {
    const url = new URL(page.url.href);
    for (const name of names) url.searchParams.delete(name);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, reset: false });
  }
  function showAll() {
    search = "";
    onlyProblems = false;
    if (on.length > 0) without(on);
  }

  const heading = (s: Section): string => {
    if (s.kind === "waits") return m.waitsHead();
    if (s.kind === "now") return m.nowHead();
    if (s.kind === "quiet") return m.quietHead();
    const away = daysFrom(now, s.at);
    return away >= 0 ? m.todayHead() : away === -1 ? m.yesterdayHead() : dayText(s.at, now, locale(), "long");
  };
  /** Under "Waits for you" the heading says that a row waits; under its day the row says it. */
  const line = (s: Section, r: Row): string => {
    if (!r.waits || s.kind === "waits") return r.line;
    return r.line ? m.waitsLine({ why: r.line }) : m.waitsHead();
  };
  const EMPTY = {
    activity: [m.emptyAll, m.emptyAllBody],
    queries: [m.emptyQueries, m.emptyQueriesBody],
    runs: [m.emptyRuns, m.emptyRunsBody],
    alerts: [m.emptyAlerts, m.emptyAlertsBody],
    requests: [m.emptyRequests, m.emptyRequestsBody],
  } as const;

  const href = (r: Row): string | undefined => {
    if (r.href) return r.href;
    if (r.kind === "run" && r.job) return resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: r.job, run: r.id });
    if (r.kind === "proposal") return resolve("/(app)/w/[ws]/approvals/[proposal]", { ws, proposal: r.id });
    return undefined;
  };
  const target = (r: Row): Opened | undefined =>
    r.kind === "query" || r.kind === "alert" || r.kind === "request" ? { kind: r.kind, id: r.id } : undefined;
</script>

{#if kinds.length === 0 && !reads.pending && !reads.blocked}
  <Empty title={m.noneTitle()} body={m.noneBody()} heading={2} />
{:else}
  {#if tab === "alerts"}<div class="ac-told"><NotNotified /></div>{/if}
  {#if !phone || on.length > 0}
    <FilterRow
      label={m.findLabel()}
      bind:search
      {...phone ? {} : { searchLabel: m.find() }}
      set={on.length}
      phone="set"
    >
      {#if !phone}
        <label class="k-filter">
          <input type="checkbox" bind:checked={onlyProblems} /><span>{m.onlyProblems()}</span>
        </label>
      {/if}
      {#each on as param (param)}
        {@const filter = filterText(param)}
        <button class="k-chip" type="button" aria-label={m.takeOff({ filter })} onclick={() => without([param])}>
          {filter}<Icon name="x" small />
        </button>
      {/each}
    </FilterRow>
  {/if}
  {#if reads.blocked}
    {@const read = reads.blocked}
    <ErrorState read error={read.error} heading={2} onRetry={() => void read.refetch()} />
  {:else if reads.pending && reads.rows.length === 0}
    <Loading lines={5} />
  {:else}
    {#each reads.failed as f (f.id)}
      <ErrorState error={f.error} title={f.title} heading={2} onRetry={() => void f.retry()} />
    {/each}
    {#each sections as s (s.id)}
      <section class="ac-section" aria-labelledby="ac-{s.id}" bind:clientWidth={width}>
        <h2 id="ac-{s.id}">{heading(s)}</h2>
        <ul class="k-list">
          {#each s.rows as r (rowKey(r))}
            {@const to = target(r)}
            <ListRow
              icon={r.icon}
              tone={r.tone}
              name={r.kind === "query" ? startOf(r.name, most) : r.name}
              href={href(r)}
              onselect={to && (() => onopen(to))}
              current={to !== undefined && to.kind === open?.kind && to.id === open.id}
              line={line(s, r)}
              end={endText(r, now, locale())}
            />
          {/each}
        </ul>
      </section>
    {:else}
      {#if finding || on.length > 0}
        <Empty title={m.foundNone()} body={m.foundNoneBody()} heading={2}>
          {#snippet actions()}<button class="k-btn" type="button" onclick={showAll}>{m.showAll()}</button>{/snippet}
        </Empty>
      {:else if reads.more}
        <Empty title={m.foundNone()} body={m.foundNoneBody()} heading={2} />
      {:else if reads.failed.length === 0}
        <Empty title={EMPTY[tab][0]()} body={EMPTY[tab][1]()} heading={2} />
      {/if}
    {/each}
    {#if reads.more}
      <div class="ac-more">
        <button class="k-btn" type="button" disabled={reads.reading} onclick={() => reads.older()}>{m.more()}</button>
      </div>
    {:else if reads.truncated}<p class="muted">{m.truncated()}</p>{/if}
  {/if}
{/if}
