<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Admin area: the frame around every `/org` page, with the organization's stream. Only an organization
     administrator has it; for anyone else the area is "not found", and none of its pages is mounted or read. The
     pages of the workspaces are there only with several. Until `/me` answers there is no frame either, so nobody sees
     Admin for a moment who must not see it. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { orgLabel, orgMenu } from "#lib/frame/admin.ts";
  import AdminHead from "#lib/frame/AdminHead.svelte";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import Hidden from "#lib/frame/Hidden.svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { children } = $props();
  const me = createQuery(meQuery);
  // With one workspace there is nothing to manage: its pages here are "not found", as their menu entry is absent.
  const several = $derived(severalWorkspaces());
  const ofWorkspaces = $derived(page.route.id?.startsWith("/(app)/org/workspaces") ?? false);
</script>

{#if me.data && (!me.data.organization_admin || (ofWorkspaces && several === false))}
  <Hidden />
{:else if me.data}
  <AreaFrame area={{ kind: "org", menu: orgMenu(several), label: orgLabel }}>
    {#snippet head()}<AdminHead />{/snippet}
    {#if several || !ofWorkspaces}
      {@render children()}
    {:else}
      <div class="k-page"><Loading /></div>
    {/if}
  </AreaFrame>
{:else}
  <main class="k-page" id="main">
    {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
  </main>
{/if}
