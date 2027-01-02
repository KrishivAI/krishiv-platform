<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pages of the settings, each with one line about how it stands. Each line is read by itself: a page whose line is
     not there yet, or could not be read, opens all the same. `first` is a part that stands before them. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { flagsQuery } from "#lib/flags/query.ts";
  import { type SettingsOf, type SettingsPage, settingsPages } from "#lib/frame/settings-pages.ts";
  import * as m from "#lib/i18n/gen/settings-overview.ts";
  import { consolePath, loadPart } from "#lib/nav.ts";
  import type { Lines } from "#lib/settings/lines.ts";
  import ListRow from "#lib/ui/ListRow.svelte";

  let {
    settings,
    first,
    inFirst = [],
  }: {
    settings: SettingsOf;
    first?: Snippet;
    /** The pages `first` leads to: they are not listed again. */
    inFirst?: readonly string[];
  } = $props();

  const flags = createQuery(() => ({ ...flagsQuery(), enabled: settings.org }));
  const pages = $derived(settingsPages({ ...settings, flags: !!flags.data?.length }));
  const shown = $derived(new Set([...pages.access, ...pages.running].map((p) => p.id)));
  let lines: Lines = $state.raw({});
  const status = loadPart(() => import("./Status.svelte"));
</script>

{#snippet part(title: string, listed: readonly SettingsPage[])}
  {#if listed.length}
    <section class="k-part">
      <h2>{title}</h2>
      <ul class="k-list">
        {#each listed as p (p.id)}
          {@const about = lines[p.id]}
          <ListRow icon={p.icon} tone={about?.tone} name={p.label} href={consolePath(p.path)} line={about?.text} />
        {/each}
      </ul>
    </section>
  {/if}
{/snippet}

{#await status then { default: Status }}<Status {settings} {shown} bind:lines />{:catch}<!-- names only -->{/await}

<div class="cols">
  {@render first?.()}
  {@render part(m.access(), pages.access)}
  {@render part(m.running(), pages.running)}
</div>
<!-- Not the page this list is on, nor one that `first` names. -->
{@render part(
  m.more(),
  pages.more.filter((p) => consolePath(p.path) !== page.url.pathname && !inFirst.includes(p.id)),
)}

<style>
  /* A row keeps its height when its line arrives. */
  .cols :global(.k-item) {
    min-height: 68px;
  }
  /* Three short lists side by side fill a wide window. */
  @container (min-width: 1700px) {
    .cols {
      display: grid;
      grid-template-columns: repeat(3, minmax(0, 1fr));
      gap: var(--space-6);
      align-items: start;
    }
    .cols > :global(section) {
      margin-top: 0;
    }
    /* A third of the window has no room for the line beside the name. */
    .cols :global(.k-item .txt:has(.line)) {
      grid-template-columns: minmax(0, 1fr);
      gap: 0;
    }
  }
</style>
