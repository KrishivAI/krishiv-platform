<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of the Shared page: one title and a tab for each list, with a link to the Access requests tab of the Access page.
     Each list keeps its own address, so links to one still work. What the open list holds is in the help beside the
     title. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/share.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  let { ws, open, help }: { ws: string; open: "with_me" | "by_me"; help: string } = $props();
  const here = (tab: typeof open) => (tab === open ? "page" : undefined);
</script>

<PageHead
  title={m.shared()}
  {help}
  back={{ href: resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: "" }), label: m.listFiles() }}
  tabsLabel={m.listPlaces()}
>
  {#snippet tabs()}
    <a class="k-tab" href={resolve("/(app)/w/[ws]/files/shared-with-me", { ws })} aria-current={here("with_me")}>
      {m.withMe()}
    </a>
    <a class="k-tab" href={resolve("/(app)/w/[ws]/files/shared-by-me", { ws })} aria-current={here("by_me")}>
      {m.byMe()}
    </a>
    {#if ACCESS_REQUESTS_SERVED}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with its query string -->
      <a class="k-tab" href="{resolve('/(app)/w/[ws]/access', { ws })}?tab=requests">{m.requests()}</a>
    {/if}
  {/snippet}
</PageHead>
