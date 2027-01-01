<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Share and Copy link buttons of an object's page. Share is there for whoever manages the object; `?share=1` opens
     the dialog, so its address can be sent. The dialog's code is loaded when it opens. With `onclosed` the page has both
     in its menu: only the dialog is here, and the page takes the focus back. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { untrack } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { managesQuery } from "#lib/access/manages.ts";
  import * as m from "#lib/i18n/gen/share-button.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import CopyLink from "./CopyLink.svelte";

  let { ws, object, name, onclosed }: { ws: string; object: string; name: string; onclosed?: () => void } = $props();

  const manages = createQuery(() => ({ ...managesQuery(ws, object), retry: false }));
  const open = $derived(manages.data === true && page.url.searchParams.get("share") === "1");
  let link: CopyLink | undefined = $state();
  let button: HTMLButtonElement | undefined = $state();
  const dialog = () => import("./ShareDialog.svelte");

  async function show(on: boolean) {
    const to = new URL(page.url.href);
    if (on) to.searchParams.set("share", "1");
    else to.searchParams.delete("share");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    await goto(to.pathname + to.search, { replace: true, reset: false });
    if (on) return;
    if (onclosed) onclosed();
    else (button ?? link)?.focus();
  }

  // Whoever gives up their own "Can manage" in the dialog loses it with the Share button: the address and the focus
  // are put right as when it is closed.
  let was = false;
  $effect(() => {
    if (was && manages.data === false) untrack(() => void show(false));
    was = open;
  });
</script>

{#if !onclosed}<CopyLink bind:this={link} />{/if}
{#if !onclosed && manages.data === true}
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
