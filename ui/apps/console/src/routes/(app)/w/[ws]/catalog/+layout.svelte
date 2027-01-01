<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pages of Tables, with the tree of everything the person may use in the section at the left. The tree stays as
     it is while pages change. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import type { Snippet } from "svelte";
  import { addressName, addressParts, PAGE_PREFIX } from "#lib/catalog/address.ts";
  import { lookupQuery } from "#lib/catalog/objects.ts";
  import DataTree from "#lib/data/DataTree.svelte";

  let { children }: { children: Snippet } = $props();

  /** The names of the page shown; a registered database stands in the tree like a catalog, other pages do not. */
  const at = $derived.by(() => {
    const parts = addressParts(page.url.pathname).filter((p) => p !== "");
    if (parts[0] === "__database") return parts.slice(1);
    return parts[0]?.startsWith(PAGE_PREFIX) ? [] : parts;
  });
  const ws = $derived(page.params.ws ?? "");
  const asked = $derived(page.url.searchParams.get("kind") ?? undefined);
  // Without a kind in the address, the one the page found. Only the page reads it.
  const shown = createQuery(() => ({
    ...lookupQuery(ws, addressName(addressParts(page.url.pathname)) ?? "", asked),
    enabled: false,
  }));
</script>

<DataTree {ws} {at} kind={asked ?? shown.data?.items[0]?.kind} />
{@render children()}
