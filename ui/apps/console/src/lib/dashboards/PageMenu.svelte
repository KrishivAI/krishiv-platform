<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What one does with a dashboard besides reading and changing it: Refresh, History, Copy link. A link that could not
     be copied is handed to the page, which shows it to copy by hand. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  let {
    title,
    change,
    refresh,
    history,
    uncopied,
  }: {
    title: string;
    /** The address that changes it, where the page has no room for a button of its own. */
    change?: string;
    /** Left out where nothing is read; null while a read is on its way. */
    refresh?: (() => void) | null;
    history: () => void;
    uncopied: (address: string) => void;
  } = $props();

  let copied = $state(false);
  let root: HTMLElement | undefined = $state();
  export const focus = () => root?.querySelector("button")?.focus();

  async function copy() {
    try {
      await navigator.clipboard.writeText(location.href);
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch {
      uncopied(location.href);
    }
  }
</script>

<span class="db-menu" bind:this={root}>
  <MoreMenu name={title}>
    {#snippet items(close)}
      {#if change}
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page's own address, from the page -->
        <a role="menuitem" href={change} onclick={close}><Icon name="sliders" small />{m.change()}</a>
      {/if}
      {#if refresh !== undefined}
        <button
          role="menuitem"
          disabled={refresh === null}
          onclick={() => {
            close();
            refresh?.();
          }}
        >
          <Icon name="refresh" small />{m.refresh()}
        </button>
      {/if}
      <button
        role="menuitem"
        onclick={() => {
          close();
          history();
        }}
      >
        <Icon name="hist" small />{m.history()}
      </button>
      <!-- The menu stays open to say that it is done. -->
      <button role="menuitem" onclick={copy}>
        <Icon name={copied ? "check" : "copy"} small />{copied ? m.linkCopied() : m.copyLink()}
      </button>
    {/snippet}
  </MoreMenu>
</span>
<span class="sr-only" role="status">{copied ? m.linkCopied() : ""}</span>
