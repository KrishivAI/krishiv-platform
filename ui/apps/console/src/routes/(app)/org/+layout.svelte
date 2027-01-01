<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's pages: the frame around every `/org` page, with the organization's stream. Only an organization
     administrator has it; for anyone else the area is "not found", and none of its pages is mounted or read. Until
     `/me` answers there is no frame either, so nobody sees them for a moment who must not see them. The settings overview
     (`/w/{ws}/settings`) leads here. With one workspace the page of the workspaces is not there. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { children } = $props();
  const me = createQuery(() => meQuery());
  const hidden = () => import("#lib/frame/Hidden.svelte");
  const several = $derived(severalWorkspaces());
  const ofWorkspaces = $derived(page.route.id?.startsWith("/(app)/org/workspaces") ?? false);
</script>

{#if !me.data}
  <main class="k-page" id="main">
    {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
  </main>
{:else if !me.data.organization_admin || (ofWorkspaces && several === false)}
  <Lazy load={hidden}>{#snippet children(Hidden)}<Hidden />{/snippet}</Lazy>
{:else}
  <AreaFrame area={{ kind: "org" }}>
    {#if several || !ofWorkspaces}{@render children()}{:else}<div class="k-page"><Loading /></div>{/if}
  </AreaFrame>
{/if}
