<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The text an alert runs: its own copy of the saved query, and what changed in the query since. -->
<script lang="ts">
  import "#lib/alerts/alerts.css";
  import "#lib/queries/queries.css";
  import { createQuery } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { savedQueryQuery } from "#lib/dashboards/edit-queries.ts";
  import * as m from "#lib/i18n/gen/alerts-detail.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Cost from "./Cost.svelte";
  import { readQuery } from "./query.ts";
  import { queryVersionQuery } from "./queries.ts";
  import SqlDiff from "./SqlDiff.svelte";

  let {
    ws,
    name,
    version,
    changed,
    every,
    on,
  }: { ws: string; name: string; version: number; changed: boolean; every: number; on: boolean } = $props();
  const query = createQuery(() => savedQueryQuery(ws, name));
  const copy = createQuery(() => ({
    ...queryVersionQuery(ws, query.data?.id ?? "", version),
    enabled: query.data !== undefined,
  }));
  // The alert says the query changed: read the query again, or the diff may compare with a cached older text.
  $effect(() => {
    if (changed) untrack(() => void query.refetch());
  });
  const gone = (e: unknown): boolean => e instanceof ApiError && (e.status === 404 || e.status === 403);
  const title = $derived(readQuery(query.data?.document).title || name);
  const text = $derived(copy.data ? readQuery(copy.data.document) : undefined);
</script>

<section class="k-panel" aria-labelledby="al-query">
  <div class="k-panel-head"><h2 id="al-query">{m.queryTitle()}</h2></div>
  <div class="k-panel-body al-stack">
    {#if gone(query.error) || gone(copy.error)}
      <p>{m.queryGone({ query: name })}</p>
    {:else if query.isError && !query.data}
      <ErrorState read error={query.error} onRetry={() => query.refetch()} />
    {:else if copy.isError && !copy.data}
      <ErrorState read error={copy.error} onRetry={() => copy.refetch()} />
    {:else if !query.data || !text}
      <Loading lines={3} />
    {:else}
      <p class="help">{m.queryCopy({ version, query: title })}</p>
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <pre class="k-code qy-sql" tabindex="0" role="region" aria-label={m.queryTitle()}>{text.sql}</pre>
      {#if changed}
        <p class="k-callout k-callout--warn al-note"><span>{m.queryChanged({ query: title })}</span></p>
        <h3>{m.queryDiff()}</h3>
        <SqlDiff before={text.sql} after={readQuery(query.data.document).sql} label={m.queryDiff()} />
      {/if}
    {/if}
  </div>
</section>
{#if text}
  <section class="k-panel" aria-labelledby="al-cost">
    <div class="k-panel-head"><h2 id="al-cost">{m.costTitle()}</h2></div>
    <div class="k-panel-body"><Cost {ws} compute={text.compute} {every} {on} /></div>
  </section>
{/if}
