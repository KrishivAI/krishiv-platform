<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of the pages of Data: the catalog and the files, as tabs. As in `AreaHead.svelte`, a person who may open
     only one of them sees it under its own name, without tabs. Apart from it for the size of the catalog's page. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- the menu's paths go through consolePath (nav.ts), which applies the base as resolve() does */
  import type { Snippet } from "svelte";
  import { createQuery } from "@tanstack/svelte-query";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { shownMenu, workspaceBase } from "#lib/frame/menu.ts";
  import { consolePath } from "#lib/nav.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  let { ws, current, actions }: { ws: string; current: "catalog" | "files"; actions?: Snippet } = $props();

  // No second try of a failed read from here: see `AreaHead.svelte`.
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws), retryOnMount: false }));
  const pages = $derived(
    shownMenu(isNotServed(caps.error) ? undefined : (caps.data?.menu ?? [])).find((e) => e.id === "data")?.pages ?? [],
  );
  const several = $derived(pages.length > 1);
</script>

{#snippet links()}
  {#each pages as p (p.id)}
    <a
      class="k-tab"
      href={consolePath(workspaceBase(ws)) + p.path}
      aria-current={p.id === current ? "page" : undefined}
    >
      {menuLabel(p.id)}
    </a>
  {/each}
{/snippet}

<PageHead
  title={menuLabel(several || caps.isPending ? "data" : current)}
  {actions}
  tabs={several ? links : undefined}
  tabsLabel={menuLabel("data")}
/>
