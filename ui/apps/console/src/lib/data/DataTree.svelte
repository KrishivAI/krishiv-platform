<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The left section of the Data pages: a search field, everything the person may use as a tree, and their own files.
     A phone goes down through the lists instead and does not load it. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { lookupQuery, nameParts } from "#lib/catalog/objects.ts";
  import { MY_FILES } from "#lib/files/places.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import * as m from "#lib/i18n/gen/data.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { dataPage } from "./opened.svelte.ts";

  let {
    ws,
    at,
    kind,
    inFiles = false,
  }: {
    ws: string;
    /** The names of the page shown, from the catalog down. */
    at: readonly string[];
    kind?: string | undefined;
    /** The page is one of the Files pages. */
    inFiles?: boolean;
  } = $props();

  const phone = new MediaQuery("(max-width: 767px)");
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const files = $derived(caps.data?.menu.includes("files") ?? false);
  // Read only where the page itself reads it too. Elsewhere the link opens `me.files`, which the server resolves, and
  // its page says so when there is none.
  const mine = createQuery(() => ({
    ...lookupQuery(ws, MY_FILES, "volume"),
    enabled: files && inFiles && !phone.current,
    retry: false,
  }));
  const own = $derived.by(() => {
    if (!files) return undefined;
    if (!inFiles) return nameParts(MY_FILES);
    const found = mine.data?.items[0];
    return found && nameParts(found.full_name);
  });
  const shown = $derived(dataPage.opened ?? at);

  const search = () => import("#lib/catalog/NameSearch.svelte");
  const tree = () => import("#lib/catalog/CatalogTree.svelte");
  showSection("left", () => (phone.current || dataPage.empty ? undefined : { label: m.treeLabel(), body }));
</script>

{#snippet body()}
  <div class="find">
    <Lazy load={search}>{#snippet children(NameSearch)}<NameSearch {ws} />{/snippet}</Lazy>
  </div>
  <Lazy load={tree}>
    {#snippet children(CatalogTree)}<CatalogTree {ws} at={shown} {kind} {files} />{/snippet}
  </Lazy>
  {#if own}
    <a
      class="own"
      href={resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: own.map(encodeURIComponent).join("/") })}
      aria-current={inFiles && [own.join("\n"), MY_FILES.replace(".", "\n")].includes(shown.join("\n"))
        ? "page"
        : undefined}
    >
      <Icon name="folder" />{m.myFiles()}
    </a>
  {/if}
{/snippet}

<style>
  /* The field's place is kept while its code loads. */
  .find {
    min-height: 40px;
    margin-bottom: var(--space-3);
  }
  .own {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-height: 32px;
    padding: 0 var(--space-2);
    border-radius: var(--radius-md);
    color: var(--text);
    text-decoration: none;
  }
  .own:hover,
  .own[aria-current] {
    background: var(--surface-2);
  }
</style>
