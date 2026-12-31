<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pages of an area, in the left section: those of the settings in their groups, or the person's own. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- consolePath (nav.ts) applies the base as resolve() does */
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import { adminCurrent, adminEntries, adminLabel, type AdminPage, groupName } from "./admin-area.ts";
  import { menuLabel } from "./labels.ts";
  import { currentEntry, ME_MENU } from "./menu.ts";

  let { settings }: { /** Without it the menu is the person's own. */ settings: AdminPage | undefined } = $props();

  const entries = $derived(settings ? adminEntries(settings) : ME_MENU.map((e) => ({ ...e, root: "/me" })));
  const current = $derived(
    settings ? adminCurrent(entries, page.url.pathname) : currentEntry(page.url.pathname, consolePath("/me"), ME_MENU),
  );
  const label = $derived(settings ? adminLabel : menuLabel);
</script>

<nav class="k-links" aria-label={settings ? m.menuSettings() : m.areaMe()}>
  <ul>
    {#each entries as e, i (e.id)}
      {@const heading = e.group === entries[i - 1]?.group ? undefined : groupName(e.group)}
      {#if heading}<li class="grp">{heading}</li>{/if}
      <li>
        <a href={consolePath((e.root ?? "/org") + e.path)} aria-current={current === e.id ? "page" : undefined}>
          {label(e.id)}
        </a>
      </li>
    {/each}
  </ul>
</nav>
