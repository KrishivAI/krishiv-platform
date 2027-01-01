<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pages of Tables, with the tree of everything the person may use in the section at the left. The tree stays as
     it is while pages change. The page of a table or another object has the window to itself, and its way back leads to
     the schema with the tree. -->
<script lang="ts">
  import { page } from "$app/state";
  import type { Snippet } from "svelte";
  import { addressParts, PAGE_PREFIX } from "#lib/catalog/address.ts";
  import DataTree from "#lib/data/DataTree.svelte";

  let { children }: { children: Snippet } = $props();

  /** The names of the page shown; a registered database stands in the tree like a catalog, other pages do not. */
  const at = $derived.by(() => {
    const parts = addressParts(page.url.pathname).filter((p) => p !== "");
    if (parts[0] === "__database") return parts.slice(1);
    return parts[0]?.startsWith(PAGE_PREFIX) ? [] : parts;
  });
  const ws = $derived(page.params.ws ?? "");
</script>

{#if at.length <= 2}<DataTree {ws} {at} />{/if}
{@render children()}
