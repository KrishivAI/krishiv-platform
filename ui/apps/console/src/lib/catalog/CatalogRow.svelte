<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One catalog in the list of the catalog's first page. The list's answer has the owner's id and no number of schemas,
     so the row reads both: the grants for the name, and the first page of schemas, which the tree reads too. A failed
     read leaves the id, or no number: the catalog's own page says why. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { isOwner } from "./owner.ts";
  import { ownerQuery, ownerText, schemasQuery } from "./queries.ts";

  let { ws, catalog, me }: { ws: string; catalog: components["schemas"]["CatalogItem"]; me: string | undefined } =
    $props();

  const foreign = $derived(catalog.kind === "foreign");
  const mine = $derived(isOwner(catalog.owner, me));
  const owner = createQuery(() => ownerQuery(ws, mine ? undefined : { kind: "catalog", id: catalog.id }));
  // A registered database's schemas are read from the database itself: not for a list.
  const schemas = createInfiniteQuery(() => ({ ...schemasQuery(ws, catalog.id), enabled: !foreign }));
  const loaded = $derived(schemas.data?.pages.reduce((n, p) => n + p.items.length, 0));
  const number = $derived(new Intl.NumberFormat(locale()));
  const count = $derived.by(() => {
    if (loaded === undefined) return "";
    return schemas.hasNextPage ? m.listSchemasMany({ n: number.format(loaded) }) : number.format(loaded);
  });
  const when = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const path = $derived(encodeURIComponent(catalog.name));
</script>

<tr>
  <td class="lead">
    {#if foreign}
      <a href={resolve("/(app)/w/[ws]/catalog/__database/[...path]", { ws, path })}>{catalog.name}</a>
    {:else}
      <a href={resolve("/(app)/w/[ws]/catalog/[...path]", { ws, path })}>{catalog.name}</a>
    {/if}
  </td>
  <td data-label={m.listType()}>{foreign ? x.external() : m.typeCatalog()}</td>
  <td data-label={m.listOwner()}>{mine ? m.ownerYou() : ownerText(owner, catalog.owner)}</td>
  <td class="num" data-label={m.listSchemas()}>{count}</td>
  <td data-label={m.listCreated()}>{when.format(new Date(catalog.created_at))}</td>
</tr>
