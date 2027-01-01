<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The person's own pages (`/me`), in the left section. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- consolePath (nav.ts) applies the base as resolve() does */
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { consolePath } from "#lib/nav.ts";
  import { menuLabel } from "./labels.ts";
  import { currentEntry, ME_MENU } from "./menu.ts";

  const current = $derived(currentEntry(page.url.pathname, consolePath("/me"), ME_MENU));
</script>

<nav class="k-links" aria-label={m.areaMe()}>
  <ul>
    {#each ME_MENU as e (e.id)}
      <li>
        <a href={consolePath(`/me${e.path}`)} aria-current={current === e.id ? "page" : undefined}>{menuLabel(e.id)}</a>
      </li>
    {/each}
  </ul>
</nav>
