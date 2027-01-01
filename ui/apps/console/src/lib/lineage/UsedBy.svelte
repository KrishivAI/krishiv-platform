<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What uses the object, on its Lineage tab: the views whose definition reads it. What was only seen to be made from it
     is in the whole picture. -->
<script lang="ts">
  import { createInfiniteQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/lineage.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { usedByQuery } from "./lineage.ts";
  import Views from "./Views.svelte";

  let { ws, node, of, table }: { ws: string; node: string; of: string; table: boolean } = $props();

  const uid = $props.id();
  const uses = createInfiniteQuery(() => ({ ...usedByQuery(ws, node), retry: false }));
</script>

<section aria-labelledby="{uid}-uses">
  <h2 id="{uid}-uses">{m.usedBy()}</h2>
  {#if uses.isError && !uses.isFetchNextPageError}
    <ErrorState
      error={uses.error}
      title={m.usedByFailed()}
      body={table ? m.tableFine() : m.viewFine()}
      details={m.support()}
      onRetry={() => void uses.refetch()}
    />
  {:else if !uses.data}
    <Loading />
  {:else}
    <Views {ws} {uses} {of} {table} />
  {/if}
</section>
