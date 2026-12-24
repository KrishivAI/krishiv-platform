<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home's content: the default compute, the caller's last work and what to start with. Home loads it on demand: the
     frame around it stays within its script budget. Get started stays when the rest cannot be read. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import type { ComputeState } from "#lib/computes/model.ts";
  import { badgeClass, minutesText, stateView } from "#lib/computes/model.ts";
  import { homeQuery, ownQueriesQuery, RECENT_SHOWN, recentRow, stepDone, type RecentItem } from "#lib/home.ts";
  import * as c from "#lib/i18n/gen/compute.ts";
  import * as m from "#lib/i18n/gen/onboarding.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { consolePath } from "#lib/nav.ts";
  import { startedText } from "#lib/queries/model.ts";
  import SampleData from "#lib/SampleData.svelte";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const { ws }: { ws: string } = $props();

  const home = createQuery(() => homeQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const me = createQuery(() => meQuery());
  const recent = $derived((home.data?.recent ?? []).slice(0, RECENT_SHOWN));
  const failed = $derived((home.data?.failed_runs ?? []).slice(0, RECENT_SHOWN));
  // The names only: a list that cannot be read leaves the rows without them.
  const hasQuery = $derived(recent.some((r) => r.kind === "query"));
  const queries = createQuery(() => ownQueriesQuery(ws, me.data?.id, hasQuery));
  const opens = (entry: string) => caps.data?.menu.includes(entry) ?? false;
  const compute = $derived(home.data?.compute);
  const view = $derived(compute && stateView(compute.state as ComputeState));
</script>

{#snippet rows(items: readonly RecentItem[])}
  <ul class="qy-live-list">
    {#each items as item (item.id)}
      {@const row = recentRow(item, queries.data ?? [])}
      <li class="qy-live-row">
        <span class={badgeClass(row.tone)}>{row.word}</span>
        <div class="qy-live-main">
          {#if row.query && opens("queries")}
            <a class="line" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: row.query })}>{row.title}</a>
          {:else}
            <span class="line">{row.title}</span>
          {/if}
          <span class="qy-meta">{startedText(row.at, Date.now(), locale())}</span>
        </div>
      </li>
    {/each}
  </ul>
{/snippet}

{#snippet done()}
  <span class="k-badge k-badge--ok"><Icon name="check" small /> {m.homeDone()}</span>
{/snippet}

{#if home.isPending}
  <Loading lines={4} />
{:else if home.error}
  <ErrorState read error={home.error} onRetry={() => home.refetch()} />
{:else}
  {#if compute && view}
    <section aria-labelledby="home-compute">
      <h2 id="home-compute">{m.homeCompute()}</h2>
      <dl class="k-stats facts">
        <div>
          <dt>{m.homeComputeName()}</dt>
          <dd>
            {#if opens("computes")}
              <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: compute.name })}>{compute.name}</a>
            {:else}{compute.name}{/if}
          </dd>
        </div>
        <div>
          <dt>{m.homeComputeState()}</dt>
          <dd><span class={badgeClass(view.tone)}>{view.word}</span></dd>
        </div>
        <div>
          <dt>{m.homeComputeSize()}</dt>
          <dd>{compute.size}</dd>
        </div>
        <div>
          <dt>{c.stopsWhenIdle()}</dt>
          <dd>
            {compute.idle_timeout_seconds == null
              ? c.idleNeverLong()
              : c.idleAfterLong({ duration: minutesText(Math.round(compute.idle_timeout_seconds / 60), true) })}
          </dd>
        </div>
      </dl>
    </section>
  {/if}
  {#if recent.length > 0}
    <section aria-labelledby="home-recent">
      <h2 id="home-recent">{m.homeRecent()}</h2>
      {@render rows(recent)}
      {#if opens("queries")}
        <p class="all"><a href={resolve("/(app)/w/[ws]/queries", { ws })}>{m.homeAllQueries()}</a></p>
      {/if}
    </section>
  {/if}
  {#if failed.length > 0}
    <section aria-labelledby="home-failed">
      <h2 id="home-failed">{m.homeFailedRuns()}</h2>
      {@render rows(failed)}
    </section>
  {/if}
{/if}

<section aria-labelledby="home-start">
  <h2 id="home-start">{m.homeStart()}</h2>
  <div class="step">
    <h3>{m.homeSample()}</h3>
    <SampleData {ws} editor={consolePath(`/w/${encodeURIComponent(ws)}/sql`)} />
  </div>
  {#if caps.data?.create.includes("connection")}
    <div class="step">
      <h3>
        {m.homeData()}
        {#if stepDone(home.data, "data_connected")}{@render done()}{/if}
      </h3>
      <p>{m.homeDataBody()}</p>
      <p><a href={resolve("/(app)/w/[ws]/catalog/__connect", { ws })}>{m.homeDataLink()}</a></p>
    </div>
  {/if}
  <div class="step">
    <h3>{m.homeLaptop()}</h3>
    <p>{m.homeLaptopBody()}</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="k-code" tabindex="0" role="region" aria-label={m.homeLaptop()}>krishiv login</pre>
  </div>
  <div class="step">
    <h3>
      {m.homeAgent()}
      {#if stepDone(home.data, "mcp_connected")}{@render done()}{/if}
    </h3>
    <p>{m.homeAgentBody()}</p>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <pre class="k-code" tabindex="0" role="region" aria-label={m.homeAgent()}>{new URL(
        consolePath(`/w/${encodeURIComponent(ws)}/mcp`),
        location.origin,
      ).href}</pre>
  </div>
</section>

<style>
  /* Sentences and queries wrap here: nothing on Home is cut at a narrow width. */
  .facts dd {
    white-space: normal;
  }
  .all {
    margin-top: var(--space-2);
  }
  .step {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    margin-block: var(--space-4);
  }
  .step > :global(*) {
    margin: 0;
  }
  .line {
    font-family: var(--font-mono);
    overflow-wrap: anywhere;
  }
</style>
