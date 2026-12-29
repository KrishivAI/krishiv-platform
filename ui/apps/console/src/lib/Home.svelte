<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home's content: what needs attention, then what to continue and what runs now, then the first steps that are not
     done. A part without rows is not there. Home loads this on demand: the frame around it stays within its script
     budget. Get started stays when the rest cannot be read. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { alertsQuery } from "#lib/alerts/queries.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import {
    agoText,
    attentionRows,
    homeQuery,
    homeRunsQuery,
    ownQueriesQuery,
    recentRow,
    ROWS_SHOWN,
    runningRows,
    stepDone,
    type Target,
  } from "#lib/home.ts";
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { consolePath } from "#lib/nav.ts";
  import { whenText } from "#lib/org/backups.ts";
  import { DEFAULT_FILTERS } from "#lib/queries/model.ts";
  import { liveQuery } from "#lib/queries/queries.ts";
  import { sampleLoadedQuery } from "#lib/sample.ts";
  import SampleData from "#lib/SampleData.svelte";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const { ws }: { ws: string } = $props();

  const caps = createQuery(() => capabilitiesQuery(ws));
  const me = createQuery(() => meQuery());
  const opens = (entry: string) => caps.data?.menu.includes(entry) ?? false;

  const home = createQuery(() => homeQuery(ws));
  const alerts = createInfiniteQuery(() => ({
    ...alertsQuery(ws, true),
    enabled: opens("alerts"),
    refetchInterval: 60_000,
  }));
  // The list has no filter for a firing alert, so every page of the person's own is read.
  $effect(() => {
    if (alerts.hasNextPage && !alerts.isFetching && !alerts.isError) void alerts.fetchNextPage();
  });
  const live = createQuery(() =>
    liveQuery(
      ws,
      DEFAULT_FILTERS,
      { me: me.data?.id, compute: undefined },
      opens("queries") && me.data?.id !== undefined,
    ),
  );
  const running = createQuery(() => homeRunsQuery(ws, "running", opens("jobs")));

  // The names only: a list that cannot be read leaves the rows without them.
  const failedItems = $derived(home.data?.failed_runs ?? []);
  const failedRuns = createQuery(() => homeRunsQuery(ws, "failed", opens("jobs") && failedItems.length > 0));
  const hasQuery = $derived(home.data?.recent.some((r) => r.kind === "query") ?? false);
  const queries = createQuery(() => ownQueriesQuery(ws, me.data?.id, hasQuery));

  const attention = $derived(
    attentionRows(alerts.data?.pages.flatMap((p) => p.items) ?? [], failedItems, failedRuns.data ?? [], locale()),
  );
  const now = $derived(runningRows(live.data ?? [], running.data ?? []).slice(0, ROWS_SHOWN));
  // What still runs is in the panel beside it.
  const recent = $derived(
    (home.data?.recent ?? [])
      .filter((r) => !live.data?.some((q) => q.statement_id === r.id) && !running.data?.some((run) => run.id === r.id))
      .slice(0, ROWS_SHOWN)
      .map((r) => recentRow(r, queries.data ?? [])),
  );
  // One message for the page: a part that could not be read must not look as if it had nothing.
  const unread = $derived([home, me, alerts, live, running].filter((q) => q.isError));

  let clock = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), 10_000);
    return () => clearInterval(timer);
  });

  // As the page opened: a sample loaded on this visit keeps its row, with the query to try.
  const loaded = createQuery(() => sampleLoadedQuery(ws));
  let sample = $state<{ ws: string; done: boolean }>();
  $effect(() => {
    if (sample?.ws !== ws && !loaded.isPending) sample = { ws, done: loaded.data === true };
  });
  const sampleDone = $derived(sample?.ws === ws && sample.done);
  const mayConnect = $derived(caps.data?.create.includes("connection") ?? false);
  const dataDone = $derived(stepDone(home.data, "data_connected"));
  const agentDone = $derived(stepDone(home.data, "mcp_connected"));
  const settled = $derived(!home.isPending && !caps.isPending && sample?.ws === ws);
  // Nothing is said to be missing before every list that is read has answered; one that is not read stays idle.
  const reading = $derived(
    [me, alerts, live, running].some((q) => q.isPending && q.fetchStatus !== "idle") ||
      (alerts.hasNextPage && !alerts.isError),
  );
  const starting = $derived(settled && !(sampleDone && agentDone && (dataDone || !mayConnect)));

  function address(t: Target): string {
    if (t.kind === "alert") return resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: t.alert });
    if (t.kind === "run") return resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: t.job, run: t.run });
    return resolve("/(app)/w/[ws]/queries/[id]", { ws, id: t.query });
  }
  const opensTarget = (t: Target | undefined): t is Target =>
    t !== undefined && (t.kind !== "query" || opens("queries"));
</script>

{#snippet name(title: string, target: Target | undefined)}
  {#if opensTarget(target)}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- address() resolves it -->
    <a class="name" href={address(target)}>{title}</a>
  {:else}<span class="name">{title}</span>{/if}
{/snippet}

{#snippet ago(at: string)}
  <time datetime={at} title={whenText(at, locale(), timeZone())}>{agoText(at, clock, locale())}</time>
{/snippet}

{#snippet stepHead(title: string, done: boolean)}
  <h3>
    {title}
    {#if done}<span class="k-badge k-badge--ok k-badge--nodot"><Icon name="check" small /> {m.homeDone()}</span>{/if}
  </h3>
{/snippet}

<div class="home">
  {#if home.isPending}
    <Loading lines={4} />
  {/if}
  {#if unread[0]}
    <ErrorState
      read
      error={unread[0].error}
      onRetry={() => {
        for (const q of unread) void q.refetch();
      }}
    />
  {/if}

  {#if attention.length > 0}
    <section class="k-panel k-panel--flush" aria-labelledby="home-attention">
      <div class="k-panel-head"><h2 id="home-attention">{m.homeAttention()}</h2></div>
      <div class="k-panel-body">
        <table class="k-grid k-grid--cards" aria-labelledby="home-attention">
          <thead>
            <tr>
              <th scope="col">{m.homeWhat()}</th>
              <th scope="col">{m.homeState()}</th>
              <th scope="col">{m.homeWhy()}</th>
              <th scope="col">{m.homeWhen()}</th>
              <th scope="col"><span class="sr-only">{m.homeAction()}</span></th>
            </tr>
          </thead>
          <tbody>
            {#each attention as row (row.id)}
              <tr>
                <td class="lead">{@render name(row.what, row.target)}</td>
                <td data-label={m.homeState()}><span class={badgeClass(row.tone)}>{row.word}</span></td>
                <td data-label={m.homeWhy()} class="wrap">{row.why}</td>
                <td data-label={m.homeWhen()}>{@render ago(row.at)}</td>
                <td class="act">
                  {#if opensTarget(row.target)}
                    {@const action = row.target.kind === "alert" ? m.homeOpenAlert() : m.homeOpen()}
                    <!-- eslint-disable svelte/no-navigation-without-resolve -- address() resolves it -->
                    <a
                      class="k-btn k-btn--sm"
                      href={address(row.target)}
                      aria-label={m.homeOpenNamed({ action, name: row.what })}
                    >
                      {action}
                    </a>
                    <!-- eslint-enable svelte/no-navigation-without-resolve -->
                  {/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    </section>
  {/if}

  {#if recent.length > 0 || now.length > 0}
    <div class="pair">
      {#if recent.length > 0}
        <section class="k-panel k-panel--flush" aria-labelledby="home-continue">
          <div class="k-panel-head"><h2 id="home-continue">{m.homeContinue()}</h2></div>
          <div class="k-panel-body">
            <table class="k-grid k-grid--cards" aria-labelledby="home-continue">
              <thead>
                <tr>
                  <th scope="col">{m.homeName()}</th>
                  <th scope="col">{m.homeKind()}</th>
                  <th scope="col">{m.homeLastUsed()}</th>
                </tr>
              </thead>
              <tbody>
                {#each recent as row (row.id)}
                  <tr>
                    <td class="lead">{@render name(row.title, row.target)}</td>
                    <td data-label={m.homeKind()}>{row.kind}</td>
                    <td data-label={m.homeLastUsed()}>{@render ago(row.at)}</td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        </section>
      {/if}
      {#if now.length > 0}
        <section class="k-panel k-panel--flush" aria-labelledby="home-running">
          <div class="k-panel-head"><h2 id="home-running">{m.homeRunning()}</h2></div>
          <div class="k-panel-body">
            <table class="k-grid k-grid--cards" aria-labelledby="home-running">
              <thead>
                <tr>
                  <th scope="col">{m.homeName()}</th>
                  <th scope="col">{m.homeState()}</th>
                  <th scope="col">{m.homeOn()}</th>
                  <th scope="col">{m.homeFor()}</th>
                </tr>
              </thead>
              <tbody>
                {#each now as row (row.id)}
                  <tr>
                    <td class="lead">{@render name(row.title, row.target)}</td>
                    <td data-label={m.homeState()}><span class={badgeClass(row.tone)}>{row.word}</span></td>
                    <td data-label={m.homeOn()}>{row.on}</td>
                    <td data-label={m.homeFor()}>
                      {row.since ? durationText(Math.max(0, clock - Date.parse(row.since)), locale()) : ""}
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
            {#if opens("queries")}
              <div class="k-grid-foot">
                <a href={resolve("/(app)/w/[ws]/queries", { ws })}>{m.homeAllQueries()}</a>
              </div>
            {/if}
          </div>
        </section>
      {/if}
    </div>
  {/if}

  {#if starting}
    <section class="k-panel" aria-labelledby="home-start">
      <div class="k-panel-head"><h2 id="home-start">{m.homeStart()}</h2></div>
      <div class="k-panel-body steps">
        <div class="step">
          {@render stepHead(m.homeSample(), sampleDone)}
          {#if !sampleDone}
            <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} quiet />
          {/if}
        </div>
        {#if mayConnect}
          <div class="step">
            {@render stepHead(m.homeData(), dataDone)}
            {#if !dataDone}
              <p><a href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>{m.homeDataLink()}</a></p>
            {/if}
          </div>
        {/if}
        <div class="step">
          {@render stepHead(m.homeAgent(), agentDone)}
          {#if !agentDone}
            <p>{m.homeAgentBody()}</p>
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <pre class="k-code" tabindex="0" role="region" aria-label={m.homeAgent()}>{new URL(
                consolePath(`/w/${encodeURIComponent(ws)}/mcp`),
                location.origin,
              ).href}</pre>
          {/if}
        </div>
      </div>
    </section>
  {:else if settled && !reading && !unread.length && !attention.length && !recent.length && !now.length}
    <p class="help">{m.homeNothing()}</p>
  {/if}
</div>

<style>
  .home {
    display: flex;
    flex-direction: column;
    gap: var(--space-4);
  }
  /* One panel alone takes the whole width; two share it, and stand below each other where a table would not fit. */
  .pair {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 420px), 1fr));
    gap: var(--space-4);
    align-items: start;
  }
  /* Long names and reasons wrap: nothing is cut off. */
  td.lead,
  .wrap {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  @media (min-width: 768px) {
    td.lead,
    .wrap {
      padding-block: var(--space-2);
    }
    .pair td.lead {
      width: 60%;
    }
  }
  /* On a phone's card the label stays whole and the reason wraps beside it. */
  .wrap::before {
    flex: none;
    overflow-wrap: normal;
  }
  .act {
    text-align: end;
  }
  h3 {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .name {
    font-weight: 600;
  }
  /* The steps that are left, beside each other where they fit. */
  .steps {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 420px), 1fr));
    gap: var(--space-4);
    align-items: start;
  }
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    min-width: 0;
  }
  .step > :global(*) {
    margin: 0;
  }
</style>
