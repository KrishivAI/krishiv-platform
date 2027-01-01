<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of a page that the workspace and the organization both have (Audit, Settings). With one workspace they are
     one entry of the Admin area, and the two sides are its tabs; a person who may open only one side sees no tabs. The
     tabs are loaded for the people who have them; without them the menu still leads to one side. The organization's
     Audit has two trails: they are its `unpaired` tabs, and stand beside the workspace's in the paired ones. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import type { ComponentProps, Snippet } from "svelte";
  import { loadPart } from "#lib/nav.ts";
  import { capabilitiesQuery, meQuery, workspacesQuery } from "#lib/session.ts";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { severalWorkspaces } from "./several.svelte.ts";

  let {
    page,
    side,
    unpaired,
    unpairedLabel,
    ...head
  }: {
    page: "audit" | "settings";
    side: "workspace" | "org" | "installation";
    unpaired?: Snippet;
    unpairedLabel?: string;
  } & Omit<ComponentProps<typeof PageHead>, "tabs" | "tabsLabel"> = $props();

  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const ws = $derived(severalWorkspaces() === false ? workspaces.data?.items[0]?.name : undefined);
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws ?? ""), enabled: ws !== undefined, retryOnMount: false }));
  const both = $derived(
    ws !== undefined && (me.data?.organization_admin ?? false) && (caps.data?.menu.includes(page) ?? false),
  );
  let part = $state.raw<typeof import("./PairTabs.svelte") | undefined>();
  $effect(() => {
    if (!both || part) return;
    loadPart(() => import("./PairTabs.svelte")).then(
      (loaded) => (part = loaded),
      () => undefined,
    );
  });
</script>

{#snippet tabs()}
  {#if part && ws !== undefined}<part.default {page} {side} {ws} />{/if}
{/snippet}

<PageHead {...head} tabs={both && part ? tabs : unpaired} tabsLabel={both && part ? part.sides() : unpairedLabel} />
