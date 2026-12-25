<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A registered database, `/w/{ws}/catalog/__database/{catalog}[/{schema}[/{table}]]`: its
     schemas, a schema's tables and a table's columns, listed live by the database through a compute and filtered by
     the caller's grants. With no compute to ask, the page says so and leads to one. Nothing here is a copy, so there
     is no comment, history or Recently deleted. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import ForeignView from "#lib/catalog/ForeignView.svelte";
  import { addressName, addressParts } from "#lib/catalog/address.ts";
  import { lookupQuery } from "#lib/catalog/objects.ts";
  import * as m from "#lib/i18n/gen/external.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const parts = $derived(addressParts(page.url.pathname).slice(1));
  const known = $derived(addressName(parts) !== undefined);
  // Only the catalog has an id here: its schemas and tables are the database's, read by name.
  const lookup = createQuery(() => ({
    ...lookupQuery(ws, addressName(parts.slice(0, 1)) ?? "", "catalog"),
    enabled: known,
    retry: false,
  }));
  const found = $derived(lookup.data?.items[0]);
  // No visible catalog of that name is the lookup's 404: a retry cannot change it.
  const missing = $derived(lookup.error instanceof ApiError && lookup.error.status === 404);
</script>

<svelte:head><title>{parts.at(-1)} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{parts.join(".")}</h1></div>
  {#if !known || missing || (lookup.isSuccess && !found)}
    <Empty title={m.dbNothing()} body={m.dbNothingBody()} icon="db" />
  {:else if lookup.isPending}
    <Loading />
  {:else if lookup.isError || !found}
    <ErrorState read error={lookup.error} onRetry={() => lookup.refetch()} />
  {:else}
    {#key found.id}<ForeignView {ws} cat={found.id} {parts} />{/key}
  {/if}
</div>
