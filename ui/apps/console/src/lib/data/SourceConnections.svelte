<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Add data, from a database: the connections of one kind that are here already, and a way to make one. A connection's
     page says what can be done with it. Loaded when a source is chosen. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { connectionsQuery } from "#lib/catalog/connections.ts";
  import { addressOf, kindName } from "#lib/catalog/connectors.ts";
  import * as m from "#lib/i18n/gen/add-data.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";

  let { ws, kind }: { ws: string; kind: string } = $props();

  const caps = createQuery(() => capabilitiesQuery(ws));
  const mayMake = $derived(caps.data?.create.includes("connection") ?? false);
  const list = createInfiniteQuery(() => connectionsQuery(ws));
  const here = $derived(list.data?.pages.flatMap((p) => p.items).filter((c) => c.kind === kind) ?? []);
  const none = $derived(here.length === 0 && !list.hasNextPage);
  const body = $derived(mayMake ? m.noConnectionBody() : m.noConnectionAsk());
</script>

{#snippet make()}
  <!-- eslint-disable svelte/no-navigation-without-resolve -- a resolved page, plus its query string -->
  <a
    class="k-btn k-btn--primary"
    href="{resolve('/(app)/w/[ws]/catalog/__connect', { ws })}?kind={encodeURIComponent(kind)}"
  >
    {m.newConnection()}
  </a>
  <!-- eslint-enable svelte/no-navigation-without-resolve -->
{/snippet}

{#if list.isPending || caps.isPending}
  <Loading lines={3} />
{:else if list.isError && !list.isFetchNextPageError}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{:else if caps.isError && !caps.data}
  <ErrorState read error={caps.error} onRetry={() => caps.refetch()} />
{:else if none}
  <Empty title={m.noConnection({ kind: kindName(kind) })} {body} heading={2} actions={mayMake ? make : undefined} />
{:else}
  <div class="ad-stack">
    <ul class="k-list" aria-label={m.connections()}>
      {#each here as c (c.id)}
        <ListRow
          icon="db"
          name={c.name}
          line={addressOf(c)}
          href={resolve("/(app)/w/[ws]/catalog/__connections/[connection]", { ws, connection: c.id })}
        />
      {/each}
    </ul>
    <More {list} label={m.moreConnections()} />
    {#if mayMake}<div class="ad-foot actions--bar">{@render make()}</div>{/if}
  </div>
{/if}
