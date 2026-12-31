<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "More" of a phone's bottom bar: every page the bar has no room for, as one list in the place of the page. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { adminEntries, adminLabel, type AdminPage } from "./admin-area.ts";
  import { menuLabel } from "./labels.ts";
  import type { MenuEntry } from "./menu.ts";

  let {
    entries,
    base,
    settings,
    waits,
  }: {
    /** The menu's entries that are not in the bar. */
    entries: readonly MenuEntry[];
    /** The path of the workspace's pages. */
    base: string;
    settings: AdminPage;
    /** What the entry of the requests says about them; empty when none waits. */
    waits: string;
  } = $props();

  const pages = $derived(adminEntries(settings));
  let first: HTMLElement | undefined = $state();
  $effect(() => first?.focus());
</script>

<div class="k-page">
  <div class="k-page-head"><h1 tabindex="-1" bind:this={first}>{m.menuMore()}</h1></div>
  <ul class="k-list">
    {#each entries.filter((e) => e.id !== "admin") as e (e.id)}
      <ListRow
        icon={e.icon}
        name={menuLabel(e.id)}
        href={base + e.path}
        end={e.id === "activity" && waits ? waits : undefined}
      />
    {/each}
  </ul>
  {#if pages.length}
    <section class="k-part">
      <h2>{m.menuSettings()}</h2>
      <ul class="k-list">
        {#each pages as e (e.id)}
          <ListRow icon={e.icon} name={adminLabel(e.id)} href={consolePath((e.root ?? "/org") + e.path)} />
        {/each}
      </ul>
    </section>
  {/if}
</div>
