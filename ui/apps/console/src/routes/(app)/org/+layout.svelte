<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The organization's pages: the frame around every `/org` page, with the organization's stream. Only an organization
     administrator has it; for anyone else the area is "not found", and none of its pages is mounted or read. Until
     `/me` answers there is no frame either, so nobody sees them for a moment who must not see them. The settings overview
     (`/w/{ws}/settings`) leads here. With one workspace the page of the workspaces is not there. After each
     return to the tab, and each sign-in or sign-out in another one, the pages are covered until the server says that it
     is still the same person. For another one the page is loaded anew: nothing that was typed, shown or read for the
     one before stays. -->
<script module lang="ts">
  /** Whose pages these were last, in this tab. */
  let shownTo: string | undefined;
</script>

<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import SameOne from "#lib/frame/SameOne.svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { children } = $props();
  const me = createQuery(() => meQuery());
  const other = $derived(!!me.data && !!shownTo && me.data.id !== shownTo);
  $effect(() => {
    if (other) location.reload();
    shownTo ??= me.data?.id;
  });
  const hidden = () => import("#lib/frame/Hidden.svelte");
  const several = $derived(severalWorkspaces());
  const ofWorkspaces = $derived(page.route.id?.startsWith("/(app)/org/workspaces") ?? false);
</script>

{#if other || !me.data}
  <main class="k-page" id="main">
    {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
  </main>
{:else if !me.data.organization_admin || (ofWorkspaces && several === false)}
  <Lazy load={hidden}>{#snippet children(Hidden)}<Hidden />{/snippet}</Lazy>
{:else}
  <AreaFrame area={{ kind: "org" }}>
    {#if several || !ofWorkspaces}{@render children()}{:else}<div class="k-page"><Loading /></div>{/if}
  </AreaFrame>
  <SameOne id={me.data.id} />
{/if}
