<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The volumes a person may read, over every schema, and last their own files. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/filespage.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { MY_FILES, placesOf, placesQuery } from "./places.ts";

  let { ws }: { ws: string } = $props();

  const places = createInfiniteQuery(() => placesQuery(ws));
  /** The person's own volume. Not every person has one, and one that cannot be read must not cost them the others. */
  const mine = createQuery(() => ({ ...lookupQuery(ws, MY_FILES, "volume"), retry: false }));
  const volumes = $derived(
    placesOf(places.data?.pages ?? [], mine.data?.items[0]).toSorted((a, b) => Number(a.mine) - Number(b.mine)),
  );
  const address = (names: string[]) =>
    resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: names.map(encodeURIComponent).join("/") });
</script>

{#if volumes.length > 0}
  <ul class="k-list" aria-label={m.filesVolumes()}>
    {#each volumes as v (v.id)}
      {@const at = nameParts(v.full_name)}
      <ListRow
        icon="folder"
        name={v.mine ? m.filesMine() : (at.at(-1) ?? v.full_name)}
        line={v.mine ? m.filesMineLine() : m.filesIn({ schema: at.slice(0, -1).join(".") })}
        href={address(at)}
      />
    {/each}
  </ul>
{/if}
{#if places.isPending || (volumes.length === 0 && mine.isPending)}
  <Loading stage={m.filesReading()} />
{:else if places.isError && !places.isFetchNextPageError}
  <ErrorState read error={places.error} onRetry={() => places.refetch()} />
{:else}
  {#if volumes.length === 0 && places.hasNextPage}
    <Empty title={m.filesNoVolumesSoFar()} body={m.filesNoVolumesSoFarBody()} heading={2} icon="folder" />
  {:else if volumes.length === 0}
    <Empty title={m.filesNoVolumes()} body={m.filesNoVolumesBody()} heading={2} icon="folder" />
  {/if}
  <More list={places} label={m.filesMoreSchemas()} />
{/if}
