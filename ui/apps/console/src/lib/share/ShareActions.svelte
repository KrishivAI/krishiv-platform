<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Share and Copy link buttons of an object's page. Share is there for whoever manages the object; `?share=1` opens
     the dialog, so its address can be sent. The dialog's code is loaded when it opens. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { managesQuery } from "#lib/access/manages.ts";
  import * as m from "#lib/i18n/gen/share-button.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import CopyLink from "./CopyLink.svelte";

  let { ws, object, name }: { ws: string; object: string; name: string } = $props();

  const manages = createQuery(() => ({ ...managesQuery(ws, object), retry: false }));
  const open = $derived(manages.data === true && page.url.searchParams.get("share") === "1");
  let button: HTMLButtonElement | undefined = $state();
  const dialog = () => import("./ShareDialog.svelte");

  async function show(on: boolean) {
    const to = new URL(page.url.href);
    if (on) to.searchParams.set("share", "1");
    else to.searchParams.delete("share");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    await goto(to.pathname + to.search, { replace: true, reset: false });
    if (!on) button?.focus();
  }
</script>

<CopyLink />
{#if manages.data === true}
  <button type="button" class="k-btn" bind:this={button} aria-haspopup="dialog" onclick={() => void show(true)}>
    {m.share()}
  </button>
{/if}
{#if open}
  <Lazy load={dialog}>
    {#snippet children(ShareDialog)}
      <ShareDialog {ws} {object} {name} onclose={() => void show(false)} />
    {/snippet}
  </Lazy>
{/if}
