<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Admin area: the frame around every `/org` page, with the organization's stream. Only an organization
     administrator has it; for anyone else the area is "not found", and none of its pages is mounted or read. Until
     `/me` answers there is no frame either, so nobody sees Admin for a moment who must not see it. With one workspace
     these pages and the workspace's own Admin pages are one area with one menu, and the page of the workspaces is not
     there. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { adminLabel, adminMenu } from "#lib/frame/admin-area.ts";
  import { orgLabel, orgMenu } from "#lib/frame/admin.ts";
  import AdminHead from "#lib/frame/AdminHead.svelte";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import Hidden from "#lib/frame/Hidden.svelte";
  import type { Area } from "#lib/frame/menu.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { capabilitiesQuery, meQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { children } = $props();
  const me = createQuery(meQuery);
  const workspaces = createQuery(workspacesQuery);
  const several = $derived(severalWorkspaces());
  /** The one workspace there is, whose Admin pages belong to this area. */
  const ws = $derived(several === false ? workspaces.data?.items[0]?.name : undefined);
  const caps = createQuery(() => ({ ...capabilitiesQuery(ws ?? ""), enabled: ws !== undefined }));
  const ids = $derived(isNotServed(caps.error) ? undefined : (caps.data?.menu ?? []));
  const area = $derived<Area>(
    ws === undefined
      ? { kind: "org", menu: orgMenu(several), label: orgLabel }
      : { kind: "org", menu: adminMenu({ ws, ids, org: true, several }), label: adminLabel },
  );
  const ofWorkspaces = $derived(page.route.id?.startsWith("/(app)/org/workspaces") ?? false);
</script>

{#if me.data && (!me.data.organization_admin || (ofWorkspaces && several === false))}
  <Hidden />
{:else if me.data}
  <AreaFrame {area}>
    {#snippet head()}<AdminHead {ws} />{/snippet}
    {#if several || !ofWorkspaces}{@render children()}{:else}<div class="k-page"><Loading /></div>{/if}
  </AreaFrame>
{:else}
  <main class="k-page" id="main">
    {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
  </main>
{/if}
