<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The views whose definition reads an object, the same on its Lineage tab and in the windows that rename or drop it.
     Only views are looked up, and only those the reader may see: an empty list says so, and a view that could not be read
     is named. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/lineage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { type LineageUsedBy, pageOf } from "./lineage.ts";
  import { kindText, shortName, unreadText } from "./words.ts";

  let {
    ws,
    uses,
    of,
    table,
  }: {
    ws: string;
    /** The object's used-by answer, read at least once. */
    uses: {
      readonly data: { pages: readonly LineageUsedBy[] } | undefined;
      readonly error: unknown;
      readonly hasNextPage: boolean;
      readonly isFetchingNextPage: boolean;
      readonly isFetchNextPageError: boolean;
      fetchNextPage: () => unknown;
    };
    /** The object's own full name: the views are named without its catalog. */
    of: string;
    /** It is called a table; anything else is a view. */
    table: boolean;
  } = $props();

  const rows = $derived(uses.data?.pages.flatMap((p) => p.items) ?? []);
  // Every page says the same about the whole answer; the newest one read is the most current.
  const coverage = $derived(uses.data?.pages.at(-1)?.coverage);
  const unread = $derived(coverage ? unreadText(coverage, of, table, locale()) : "");
</script>

{#if rows.length > 0}
  <ul class="k-list">
    {#each rows as use (`${use.kind}:${use.id}:${use.part ?? ""}:${use.access}`)}
      <ListRow
        icon="table"
        name={shortName({ id: use.id, name: use.name }, of)}
        href={pageOf(ws, { name: use.name })}
        line={kindText(use.kind)}
      />
    {/each}
  </ul>
  <More list={uses} label={m.more()} />
{:else}
  <Empty title={m.usedByNone()} />
{/if}
{#if unread}<p class="v-note">{unread}</p>{/if}
<p class="v-note muted">{table ? m.onlyViewsTable() : m.onlyViewsView()}</p>

<style>
  .v-note {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
