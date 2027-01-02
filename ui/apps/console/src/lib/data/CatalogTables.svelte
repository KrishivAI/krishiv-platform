<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The schemas of one catalog, each with its tables. Schemas that belong to a person come last. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { schemasQuery, type CatalogObject, type CatalogSummary } from "#lib/catalog/queries.ts";
  import * as m from "#lib/i18n/gen/data.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import type { Tally } from "./found.svelte.ts";
  import SchemaTables from "./SchemaTables.svelte";
  import { madeBySomebody } from "./tables.ts";

  let {
    ws,
    catalog,
    only,
    tally,
    open,
    onopen,
  }: {
    ws: string;
    catalog: CatalogSummary;
    /** The one catalog there is: a schema's own name says enough. */
    only: boolean;
    tally: Tally;
    open: string | undefined;
    onopen: (o: CatalogObject) => void;
  } = $props();

  /** Each schema is a read of its own, so they are read some at a time. */
  const STEP = 20;
  let most = $state(STEP);
  const list = createInfiniteQuery(() => schemasQuery(ws, catalog.id));
  const schemas = $derived(
    (list.data?.pages ?? [])
      .flatMap((p) => p.items)
      .toSorted((a, b) => Number(!!a.personal_of) - Number(!!b.personal_of)),
  );
  const gone = $derived(list.error instanceof ApiError && list.error.status === 404);
  const failed = $derived(list.isError && !gone && !list.isFetchNextPageError);
  const more = $derived(schemas.length > most || list.hasNextPage);
  // Drawn in a keyed block: another catalog is another component.
  // svelte-ignore state_referenced_locally
  tally.follow(catalog.id, () => ({
    waiting: list.isPending,
    tables: 0,
    others: schemas.filter(madeBySomebody).length,
    failed,
    more,
  }));

  function next() {
    most += STEP;
    if (schemas.length < most && list.hasNextPage && !list.isFetchingNextPage) void list.fetchNextPage();
  }
</script>

{#if failed}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{/if}
{#each schemas.slice(0, most) as s (s.id)}
  <SchemaTables {ws} schema={s} title={only ? s.name : `${catalog.name}.${s.name}`} {tally} {open} {onopen} />
{/each}
{#if list.isFetchNextPageError}
  <ErrorState error={list.error} onRetry={() => list.fetchNextPage()} />
{:else if more}
  <p>
    <button class="k-btn" type="button" disabled={list.isFetchingNextPage} onclick={next}>{m.moreSchemas()}</button>
  </p>
{/if}
