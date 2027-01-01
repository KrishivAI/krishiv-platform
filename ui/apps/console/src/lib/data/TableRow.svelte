<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A table in the Data page's list. The list of objects says neither rows nor the last change of the data, so a row
     asks for its table's commits while it is on the screen; until then, and where they say nothing, it says what the
     object is. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import { kindWord } from "#lib/catalog/kinds.ts";
  import type { CatalogObject } from "#lib/catalog/queries.ts";
  import { statsQuery } from "#lib/catalog/tablestats.ts";
  import { capital } from "#lib/format.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { tableLine } from "./tables.ts";

  let { ws, o, current, onopen }: { ws: string; o: CatalogObject; current: boolean; onopen: () => void } = $props();

  let mark = $state<HTMLElement>();
  let seen = $state(false);
  // A row that only passes while the page is scrolled asks for nothing.
  $effect(() => {
    if (!mark) return;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const watch = new IntersectionObserver(([at]) => {
      clearTimeout(timer);
      if (at?.isIntersecting) timer = setTimeout(() => (seen = true), 150);
      else seen = false;
    });
    watch.observe(mark);
    return () => {
      clearTimeout(timer);
      watch.disconnect();
    };
  });
  const stats = createInfiniteQuery(() => ({
    ...statsQuery(ws, o.id),
    enabled: seen && o.kind === "table",
    retry: false,
  }));
  const known = $derived(tableLine(stats.data?.pages[0]?.items ?? [], Date.now(), locale()));
  // While the numbers are on their way the row keeps its height and says nothing yet.
  const wait = $derived(o.kind === "table" && stats.isPending && !stats.isError);
  const line = $derived(known ?? (wait ? "\u00a0" : o.comment || capital(kindWord(o.kind), locale())));
</script>

<ListRow icon="table" name={o.name} {line} {current} onselect={onopen}>
  <span class="mark" bind:this={mark}></span>
</ListRow>

<style>
  .mark {
    position: absolute;
    inset: 0;
    pointer-events: none;
  }
</style>
