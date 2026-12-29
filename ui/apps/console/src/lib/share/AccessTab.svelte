<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Access tab of an object's page: who may use the object, in the words of the Share dialog. Whoever manages it
     changes it here (the dialog's panel); anybody else sees the list. The single permissions, with the end of each, are
     below it for what no level says. A failed check of who manages shows the list read-only, says so and offers to ask
     again. Its own chunk: a page loads it when the tab opens. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import "#lib/access/access.css";
  import { managesQuery } from "#lib/access/manages.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { ws, object, name }: { ws: string; object: string; name: string } = $props();
  const manages = createQuery(() => ({ ...managesQuery(ws, object), retry: false }));
  // A failed check, even after one that said yes, leaves the list read-only.
  const manage = $derived(!manages.isError && manages.data === true);
  let single = $state(false);

  const panel = () => import("./SharePanel.svelte");
  const list = () => import("./AccessList.svelte");
  const grants = () => import("#lib/access/GrantsTab.svelte");
</script>

<div class="stack">
  <h2 class="sr-only">{m.accessTitle()}</h2>
  {#if manages.isPending}
    <Loading lines={3} />
  {:else}
    {#if manages.isError}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />{m.manageFailed()}
        <button class="k-btn k-btn--sm" type="button" onclick={() => manages.refetch()}>{m.manageRetry()}</button>
      </div>
    {/if}
    {#if manage}
      <Lazy load={panel} loading={Loading}>
        {#snippet children(SharePanel)}
          {#key object}<SharePanel {ws} {object} {name} />{/key}
        {/snippet}
      </Lazy>
    {:else}
      <Lazy load={list} loading={Loading}>
        {#snippet children(AccessList)}
          <AccessList {ws} {object} {name} />
        {/snippet}
      </Lazy>
    {/if}
    <details class="at-more" bind:open={single}>
      <summary>{m.single()}</summary>
      {#if single}
        <Lazy load={grants} loading={Loading}>
          {#snippet children(GrantsTab)}
            {#key object}<GrantsTab {ws} {object} {manage} />{/key}
          {/snippet}
        </Lazy>
      {/if}
    </details>
  {/if}
</div>

<style>
  .at-more > summary {
    cursor: pointer;
  }
  @media (pointer: coarse), (max-width: 767px) {
    .at-more > summary {
      min-height: 44px;
      padding-block: var(--space-3);
    }
  }
</style>
