<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An alert's evaluations: a strip that shows the run of states at a glance, and the same evaluations as a table. -->
<script lang="ts">
  import "./alerts.css";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/alerts-detail.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { evaluationsQuery } from "./queries.ts";
  import { stateView } from "./state.ts";
  import { numberText, whyText } from "./text.ts";

  let { ws, alert, live }: { ws: string; alert: string; live: boolean } = $props();
  const list = createInfiniteQuery(() => evaluationsQuery(ws, alert, live));
  const shown = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const STRIP = 60;
  /** The table starts with the newest ones only; "Show more" adds what was read already, then reads on. */
  const FIRST = 10;
  /** The alert whose whole list was asked for: another alert starts with its newest again. */
  let opened = $state<string>();
  const listed = $derived(opened === alert ? shown : shown.slice(0, FIRST));
  const more = $derived(listed.length < shown.length || list.hasNextPage);
  function showMore() {
    const held = listed.length < shown.length;
    opened = alert;
    if (!held) void list.fetchNextPage();
  }
  // The time of each reading, not of the page's load: a page left open past midnight dates yesterday's evaluations.
  const at = (iso: string): string => startedText(iso, Date.now(), locale());
</script>

<section class="al-stack" aria-labelledby="al-history">
  <h2 id="al-history">{m.historyTitle()}</h2>
  {#if list.isPending}
    <Loading lines={4} />
  {:else if list.isError && !list.data}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if shown.length === 0}
    <Empty title={m.historyNone()} body={m.historyNoneBody()} icon="bell" />
  {:else}
    <ol class="al-strip" aria-label={m.stripLabel()}>
      {#each shown.slice(0, STRIP) as e (e.id)}
        {@const text = m.stripItem({ time: at(e.started_at), state: stateView(e.state).word })}
        <li title={text}>
          <span class="al-dot al-dot--{e.state}" aria-hidden="true"></span><span class="sr-only">{text}</span>
        </li>
      {/each}
    </ol>
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
      <table class="k-grid k-grid--cards">
        <thead>
          <tr>
            <th>{m.colTime()}</th><th>{m.colState()}</th><th class="num">{m.colObserved()}</th>
            <th class="num">{m.colTook()}</th><th>{m.colStatement()}</th>
          </tr>
        </thead>
        <tbody>
          {#each listed as e (e.id)}
            {@const state = stateView(e.state)}
            <tr>
              <td class="lead" data-label={m.colTime()}>{at(e.started_at)}</td>
              <td data-label={m.colState()}>
                <span class={badgeClass(state.tone)}>{state.word}</span>
                {#if e.error_class}<span title={e.error_class}>{whyText(e.error_class)}</span>{/if}
              </td>
              <td class="num" data-label={m.colObserved()}>
                {e.observed == null ? "–" : numberText(e.observed, locale())}
              </td>
              <td class="num" data-label={m.colTook()}>
                {durationText(Date.parse(e.ended_at) - Date.parse(e.started_at), locale())}
              </td>
              <td data-label={m.colStatement()}>
                {#if e.statement_id}
                  <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: e.statement_id })}>{m.openStatement()}</a>
                {:else}–{/if}
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
      {#if more}
        <div class="k-grid-foot">
          <button class="k-btn k-btn--sm" disabled={list.isFetchingNextPage} onclick={showMore}>
            {m.showMore()}
          </button>
        </div>
      {/if}
    </div>
    {#if list.isFetchNextPageError}<ErrorState error={list.error} onRetry={() => list.fetchNextPage()} />{/if}
  {/if}
</section>
