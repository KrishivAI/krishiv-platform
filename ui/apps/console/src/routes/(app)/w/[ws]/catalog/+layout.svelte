<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog explorer: one search field and the tree of everything the person may use, beside the page of what is
     chosen in it. The tree stays as it is while pages change. From 1024 it stands beside the page; from 768 it opens
     from the side; a phone goes down level by level instead, and does not load it. The page of a table or another
     object has the window to itself, and its way back leads to the schema with the tree. -->
<script lang="ts">
  import { afterNavigate } from "$app/navigation";
  import { page } from "$app/state";
  import { type Snippet, untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { addressParts, PAGE_PREFIX } from "#lib/catalog/address.ts";
  import * as m from "#lib/i18n/gen/explorer.ts";
  import { loadPart } from "#lib/nav.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { children }: { children: Snippet } = $props();

  const ws = $derived(page.params.ws ?? "");
  const wide = new MediaQuery("(min-width: 1024px)");
  const middle = new MediaQuery("(min-width: 768px) and (max-width: 1023px)");
  const search = () => import("#lib/catalog/NameSearch.svelte");
  const tree = () => import("#lib/catalog/CatalogTree.svelte");
  /** The names of the page shown; a registered database stands in the tree like a catalog, other pages do not. */
  const at = $derived.by(() => {
    const parts = addressParts(page.url.pathname).filter((p) => p !== "");
    if (parts[0] === "__database") return parts.slice(1);
    return parts[0]?.startsWith(PAGE_PREFIX) ? [] : parts;
  });

  const alone = $derived(at.length > 2);
  const beside = $derived(wide.current && !alone);
  const drawer = $derived(middle.current && !alone);
  // What stands beside the page is asked for with it; a part that does not load says so in its place.
  if (untrack(() => beside || drawer)) void loadPart(search).catch(() => undefined);
  if (untrack(() => beside)) void loadPart(tree).catch(() => undefined);

  let open = $state(false);
  let dialog = $state<HTMLDialogElement>();
  $effect(() => {
    if (open) dialog?.showModal();
  });
  // The drawer goes with its width, without a close event; it does not open by itself when that width is back.
  $effect(() => {
    if (!drawer) open = false;
  });
  afterNavigate(() => dialog?.close());
</script>

<!-- The page is drawn in one place at every width: a second place would build it anew when the window is resized or
     the tablet turned, and lose an open dialog and what was typed. -->
<div class="ex" class:beside>
  {#if beside}
    <div class="side">
      <div class="field">
        <Lazy load={search}>{#snippet children(NameSearch)}<NameSearch {ws} />{/snippet}</Lazy>
      </div>
      <Lazy load={tree}>
        {#snippet children(CatalogTree)}<CatalogTree {ws} {at} />{/snippet}
      </Lazy>
    </div>
  {:else if drawer}
    <div class="bar">
      <button type="button" class="k-btn" aria-haspopup="dialog" onclick={() => (open = true)}>
        <Icon name="db" />{m.browse()}
      </button>
      <div class="field find">
        <Lazy load={search}>{#snippet children(NameSearch)}<NameSearch {ws} />{/snippet}</Lazy>
      </div>
    </div>
    {#if open}
      <dialog bind:this={dialog} class="drawer" aria-label={m.title()} onclose={() => (open = false)}>
        <header>
          <h2>{m.title()}</h2>
          <button type="button" class="k-btn k-btn--icon" aria-label={m.close()} onclick={() => dialog?.close()}>
            <Icon name="x" />
          </button>
        </header>
        <Lazy load={tree}>
          {#snippet children(CatalogTree)}<CatalogTree {ws} {at} />{/snippet}
        </Lazy>
      </dialog>
    {/if}
  {/if}
  <div class="page">{@render children()}</div>
</div>

<style>
  .beside {
    display: grid;
    grid-template-columns: 280px minmax(0, 1fr);
    min-height: calc(100dvh - var(--topbar-h) - var(--bar-b));
  }
  .side {
    position: sticky;
    top: var(--topbar-h);
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    height: calc(100dvh - var(--topbar-h) - var(--bar-b));
    padding: var(--space-3);
    overflow-y: auto;
    border-right: 1px solid var(--border);
    background: var(--bg-subtle);
  }
  .page {
    min-width: 0;
  }
  .bar {
    display: flex;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-6);
    border-bottom: 1px solid var(--border);
  }
  /* The field's place is kept while its code loads. */
  .field {
    min-height: 40px;
  }
  .find {
    flex: 1;
    max-width: 28rem;
  }
  .drawer {
    width: min(360px, 90vw);
    height: 100dvh;
    max-height: none;
    margin: 0;
    padding: var(--space-3);
    border: 0;
    border-right: 1px solid var(--border);
    background: var(--bg);
    color: var(--text);
  }
  .drawer::backdrop {
    background: rgb(0 0 0 / 45%);
  }
  .drawer header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    margin-bottom: var(--space-2);
  }
  .drawer h2 {
    margin: 0;
  }
  @media (min-width: 1600px) {
    .beside {
      grid-template-columns: 320px minmax(0, 1fr);
    }
  }
</style>
