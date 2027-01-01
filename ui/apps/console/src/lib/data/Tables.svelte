<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The tables a person may read, by schema, and at the end the databases and connections beside them. Every schema is a
     read of its own, shared with the tree; the page waits for the first of all of them, so that sections do not jump. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { addressOf } from "#lib/catalog/address.ts";
  import { connectionsQuery } from "#lib/catalog/connections.ts";
  import { catalogsQuery, type CatalogObject } from "#lib/catalog/queries.ts";
  import * as m from "#lib/i18n/gen/data.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import CatalogTables from "./CatalogTables.svelte";
  import { Tally } from "./found.svelte.ts";
  import { BUILT_IN } from "./tables.ts";

  let {
    ws,
    phone,
    mayAdd,
    open,
    onopen,
    onempty,
  }: {
    ws: string;
    phone: boolean;
    /** Whether the person may add data: the empty page then has the button. */
    mayAdd: boolean;
    open: string | undefined;
    onopen: (o: CatalogObject) => void;
    /** Whether there is nothing at all: the page's head then has no button, the empty page has it. */
    onempty: (empty: boolean) => void;
  } = $props();

  const STEP = 5;
  let most = $state(STEP);
  const tally = new Tally();
  const catalogs = createInfiniteQuery(() => catalogsQuery(ws));
  const items = $derived((catalogs.data?.pages ?? []).flatMap((p) => p.items));
  const own = $derived(items.filter((c) => c.kind !== "foreign"));
  const databases = $derived(items.filter((c) => c.kind === "foreign"));
  // A server without connections answers 404: then there is no list, and nothing to say.
  const connections = createInfiniteQuery(() => ({ ...connectionsQuery(ws), retry: false }));
  const linked = $derived((connections.data?.pages ?? []).flatMap((p) => p.items));
  const connectionsFailed = $derived(
    connections.isError &&
      !connections.isFetchNextPageError &&
      !(connections.error instanceof ApiError && connections.error.status === 404),
  );

  const moreCatalogs = $derived(own.length > most || catalogs.hasNextPage);
  let ready = $state(false);
  $effect(() => {
    if (!catalogs.isPending && !tally.waiting) ready = true;
  });
  const none = $derived(ready && catalogs.isSuccess && tally.tables === 0 && !tally.failed && !tally.waiting);
  const some = $derived(none && (tally.more || moreCatalogs));
  const empty = $derived(none && !some);
  // Everything else somebody made is reached by the tree and the search, so these stay for it.
  const nothing = $derived(
    empty &&
      tally.others === 0 &&
      own.filter((c) => !BUILT_IN.has(c.name)).length <= 1 &&
      databases.length === 0 &&
      linked.length === 0 &&
      !connections.isPending &&
      !connectionsFailed,
  );
  $effect(() => onempty(nothing));

  function next() {
    most += STEP;
    if (own.length < most && catalogs.hasNextPage && !catalogs.isFetchingNextPage) void catalogs.fetchNextPage();
  }
  const connectionList = () => import("#lib/catalog/ConnectionList.svelte");
</script>

{#if catalogs.isError && !catalogs.isFetchNextPageError}
  <ErrorState read error={catalogs.error} onRetry={() => catalogs.refetch()} />
{:else}
  {#if !ready}<Loading />{/if}
  <div hidden={!ready}>
    {#if empty}
      <Empty
        title={m.noneTitle()}
        body={!mayAdd ? m.noneBodyRead() : phone ? m.noneBodyPhone() : m.noneBody()}
        heading={2}
      >
        {#snippet actions()}
          {#if mayAdd && nothing}
            <a
              class="k-btn k-btn--primary"
              href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path: "__new-table" })}
            >
              {m.addData()}
            </a>
          {/if}
        {/snippet}
      </Empty>
    {:else if some}
      <p role="status">{m.noneSoFar()}</p>
    {/if}
    {#each own.slice(0, most) as c (c.id)}
      <CatalogTables {ws} catalog={c} only={own.length === 1 && !catalogs.hasNextPage} {tally} {open} {onopen} />
    {/each}
    {#if catalogs.isFetchNextPageError}
      <ErrorState error={catalogs.error} onRetry={() => catalogs.fetchNextPage()} />
    {:else if moreCatalogs}
      <p>
        <button class="k-btn" type="button" disabled={catalogs.isFetchingNextPage} onclick={next}>
          {m.moreCatalogs()}
        </button>
      </p>
    {/if}

    {#if databases.length > 0}
      <section aria-labelledby="dt-databases">
        <h2 id="dt-databases">{m.databases()}</h2>
        <ul class="k-list">
          {#each databases as c (c.id)}
            <ListRow
              icon="db"
              name={c.name}
              line={c.comment || m.databaseLine()}
              href={addressOf(ws, "__database", c.name)}
            />
          {/each}
        </ul>
      </section>
    {/if}
    {#if linked.length > 0}
      <section aria-labelledby="dt-connections">
        <h2 id="dt-connections">{x.connections()}</h2>
        <Lazy load={connectionList}>
          {#snippet children(ConnectionList)}<ConnectionList {ws} items={linked} />{/snippet}
        </Lazy>
        <More list={connections} label={m.moreConnections()} />
      </section>
    {:else if connectionsFailed}
      <section aria-labelledby="dt-connections">
        <h2 id="dt-connections">{x.connections()}</h2>
        <ErrorState error={connections.error} onRetry={() => connections.refetch()} />
      </section>
    {/if}
  </div>
{/if}

<style>
  h2 {
    margin: var(--space-8) 0 var(--space-2);
    font: var(--t-section);
  }
</style>
