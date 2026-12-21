<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Admin area: the frame around every `/org` page, with the organization's stream. Only an organization
     administrator has it; for anyone else the area is "not found", and none of its pages is mounted or read. Until
     `/me` answers there is no frame either, so nobody sees Admin for a moment who must not see it. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { ORG_MENU, orgLabel } from "#lib/frame/admin.ts";
  import AdminHead from "#lib/frame/AdminHead.svelte";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import Hidden from "#lib/frame/Hidden.svelte";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  let { children } = $props();
  const me = createQuery(meQuery);
</script>

{#if me.data?.organization_admin}
  <AreaFrame area={{ kind: "org", menu: ORG_MENU, label: orgLabel }}>
    {#snippet head()}<AdminHead />{/snippet}
    {@render children()}
  </AreaFrame>
{:else if me.data}
  <Hidden />
{:else}
  <main class="k-page" id="main">
    {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
  </main>
{/if}
