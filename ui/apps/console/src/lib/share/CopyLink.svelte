<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Copy link: this page's address, without the parameter that opens the Share dialog. Without a clipboard the address
     is shown to copy by hand. -->
<script lang="ts">
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/share-button.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let copied = $state(false);
  let failed = $state("");
  const id = $props.id();
  let button: HTMLButtonElement | undefined = $state();
  export const focus = () => button?.focus();

  async function copy() {
    const at = new URL(page.url.href);
    at.searchParams.delete("share");
    const address = at.origin + at.pathname + at.search;
    failed = "";
    try {
      await navigator.clipboard.writeText(address);
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch {
      failed = address;
    }
  }
</script>

<button type="button" class="k-btn" bind:this={button} onclick={copy}>
  <Icon name={copied ? "check" : "copy"} small />{m.copyLink()}
</button>
<span class="sr-only" role="status">{copied ? m.copied() : ""}</span>
{#if failed}
  <div class="k-field" role="alert">
    <label for="{id}-a">{m.copyFailed()}</label>
    <input id="{id}-a" class="k-input" readonly value={failed} onfocus={(e) => e.currentTarget.select()} />
  </div>
{/if}
