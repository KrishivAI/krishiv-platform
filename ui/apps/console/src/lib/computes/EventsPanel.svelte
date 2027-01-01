<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A compute's Events tab: what happened to it, newest first. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { computeEventsQuery } from "#lib/computes/queries.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { ws, compute }: { ws: string; compute: string } = $props();

  const events = createQuery(() => computeEventsQuery(ws, compute, true));
  const dateTime = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );
</script>

<section class="k-panel k-panel--flush" aria-labelledby="events-h">
  <div class="k-panel-head"><h2 id="events-h">{m.eventsLabel()}</h2></div>
  {#if events.isPending}
    <div class="k-panel-body k-panel-body--text"><Loading lines={3} /></div>
  {:else if events.isError}
    <div class="k-panel-body k-panel-body--text">
      <ErrorState read error={events.error} onRetry={() => events.refetch()} />
    </div>
  {:else if events.data.items.length === 0}
    <Empty title={m.eventsEmptyTitle()} body={m.eventsEmptyBody()} icon="hist" />
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.eventsLabel()}>
      <table class="k-grid k-grid--cards c-list">
        <thead><tr><th>{m.colWhen()}</th><th>{m.colWhat()}</th><th class="c-opt">{m.colWho()}</th></tr></thead>
        <tbody>
          {#each events.data.items as e (e.seq)}
            <tr>
              <td class="lead" data-label={m.colWhen()}><time datetime={e.at}>{dateTime(e.at)}</time></td>
              <td data-label={m.colWhat()}><code>{e.reason}</code> {e.message}</td>
              <td class="c-opt" data-label={m.colWho()}>{e.actor?.name ?? "—"}</td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>
