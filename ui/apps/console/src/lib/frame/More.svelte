<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "More" of a phone's bottom bar: every page the bar has no room for, as one list in the place of the page; of the
     settings those that many people open, and last the overview, which leads to the others. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { flagsQuery } from "#lib/flags/query.ts";
  import { organization } from "#lib/i18n/gen/admin.ts";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { menuLabel } from "./labels.ts";
  import type { MenuEntry } from "./menu.ts";
  import { overviewPath, type SettingsOf, settingsPages } from "./settings-pages.ts";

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
    settings: SettingsOf;
    /** What the entry of the requests says about them; empty when none waits. */
    waits: string;
  } = $props();

  // Only the list without a workspace names the page.
  const flags = createQuery(() => ({ ...flagsQuery(), enabled: settings.org && settings.ws === undefined }));
  const pages = $derived.by(() => {
    const { access, running, more } = settingsPages({ ...settings, flags: !!flags.data?.length });
    const listed = [...access, ...running];
    if (listed.length === 0 && more.length === 0) return [];
    // Without a workspace there is no overview to lead to the others.
    if (settings.ws === undefined) return [...listed, ...more];
    return [
      ...listed,
      { id: "overview", icon: "home" as const, path: overviewPath(settings.ws), label: organization() },
    ];
  });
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
          <ListRow icon={e.icon} name={e.label} href={consolePath(e.path)} />
        {/each}
      </ul>
    </section>
  {/if}
</div>
