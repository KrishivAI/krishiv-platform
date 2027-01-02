<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The copies people made of a pipeline to test a change, under its updates. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/pipelines-copy.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { copyTitle, diffQuery, onDay } from "./copies.ts";
  import type { Pipeline } from "./model.ts";
  import { copiesQuery } from "./queries.ts";

  let { ws, pipeline, me, now }: { ws: string; pipeline: Pipeline; me: string | undefined; now: number } = $props();

  const copies = createInfiniteQuery(() => copiesQuery(ws, pipeline.id));
  const list = $derived(copies.data?.pages.flatMap((c) => c.items) ?? []);
  const own = $derived(list.find((c) => c.owner.id === me));
  const diff = createQuery(() => ({ ...diffQuery(ws, own?.id ?? ""), enabled: own?.state !== undefined }));

  function line(c: Pipeline): string {
    const day = onDay(c.copy?.expires_at, now, locale());
    const count = c === own ? (diff.data?.datasets.length ?? 0) : 0;
    return count > 0 ? m.tablesDiffer({ count, day }) : m.ends({ day });
  }
</script>

{#if list.length > 0}
  <section class="jb-part" aria-labelledby="pl-copies">
    <h2 id="pl-copies">{m.copies()}</h2>
    <ul class="k-list" aria-label={m.copiesLabel()}>
      {#each list as c (c.id)}
        <ListRow
          icon="pipe"
          name={copyTitle(c, pipeline.name)}
          href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: c.id })}
          line={line(c)}
        />
      {/each}
    </ul>
    {#if copies.isFetchNextPageError}<ErrorState error={copies.error} title={m.copiesFailed()} />{/if}
    {#if copies.hasNextPage}
      <div class="jb-more">
        <button
          class="k-btn k-btn--sm"
          disabled={copies.isFetchingNextPage}
          onclick={() => void copies.fetchNextPage()}
        >
          {m.more()}
        </button>
      </div>
    {/if}
  </section>
{/if}
