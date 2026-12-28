<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of a page that the workspace and the organization both have (Audit, Settings). With one workspace they are
     one entry of the Admin area, and the two sides are its tabs; a person who may open only one side sees no tabs. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import type { ComponentProps } from "svelte";
  import * as a from "#lib/i18n/gen/admin.ts";
  import { capabilitiesQuery, meQuery, workspacesQuery } from "#lib/session.ts";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { severalWorkspaces } from "./several.svelte.ts";

  let {
    page,
    side,
    ...head
  }: { page: "audit" | "settings"; side: "workspace" | "org" } & Omit<
    ComponentProps<typeof PageHead>,
    "tabs" | "tabsLabel"
  > = $props();

  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const ws = $derived(severalWorkspaces() === false ? workspaces.data?.items[0]?.name : undefined);
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws ?? ""), enabled: ws !== undefined, retryOnMount: false }));
  const both = $derived(
    ws !== undefined && (me.data?.organization_admin ?? false) && (caps.data?.menu.includes(page) ?? false),
  );
</script>

{#snippet tabs()}
  {#if ws !== undefined}
    <a
      class="k-tab"
      href={page === "audit" ? resolve("/(app)/w/[ws]/audit", { ws }) : resolve("/(app)/w/[ws]/settings", { ws })}
      aria-current={side === "workspace" ? "page" : undefined}
    >
      {a.sideWorkspace()}
    </a>
    <a
      class="k-tab"
      href={page === "audit" ? resolve("/(app)/org/audit") : resolve("/(app)/org/settings")}
      aria-current={side === "org" ? "page" : undefined}
    >
      {a.sideInstallation()}
    </a>
  {/if}
{/snippet}

<PageHead {...head} tabs={both ? tabs : undefined} tabsLabel={a.sides()} />
