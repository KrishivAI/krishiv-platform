<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog, schema or object page, `/w/{ws}/catalog/{cat}[/{sch}[/{obj}]]` (U1, UI1-8). The
     address holds names; the page reads the lookup once for the id, then the object (or the catalog or
     schema) by id. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { addressName, addressParts, lookupQuery } from "#lib/catalog/objects.ts";
  import FolderView from "#lib/catalog/FolderView.svelte";
  import ObjectView from "#lib/catalog/ObjectView.svelte";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const segments = $derived(addressParts(page.url.pathname));
  const name = $derived(addressName(segments));
  const lookup = createQuery(() => ({ ...lookupQuery(ws, name ?? ""), enabled: name !== undefined, retry: false }));
</script>

<svelte:head><title>{segments.at(-1)} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{lookup.data?.full_name ?? segments.join(".")}</h1></div>
  {#if name === undefined}
    <Empty title={m.objectNotFound()} body="" icon="db" />
  {:else if lookup.isPending}
    <Loading />
  {:else if lookup.isError}
    <ErrorState read error={lookup.error} title={m.objectNotFound()} onRetry={() => lookup.refetch()} />
  {:else if lookup.data.kind === "catalog" || lookup.data.kind === "schema"}
    {#key lookup.data.id}<FolderView {ws} kind={lookup.data.kind} id={lookup.data.id} parts={segments} />{/key}
  {:else}
    {#key lookup.data.id}<ObjectView {ws} id={lookup.data.id} />{/key}
  {/if}
</div>
