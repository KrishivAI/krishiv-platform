<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- `/`: opens the workspace used last, else the first one the person may see; signed out, the 401 goes to /login. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/frame.ts";
  import { lastWorkspace } from "#lib/prefs.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const workspaces = createQuery(workspacesQuery);

  $effect(() => {
    const items = workspaces.data?.items;
    if (!items?.length) return;
    const last = lastWorkspace();
    const target = items.find((w) => w.name === last) ?? items[0];
    if (target) void goto(resolve("/(app)/w/[ws]", { ws: target.name }), { replaceState: true });
  });
</script>

<svelte:head><title>{m.productName()}</title></svelte:head>
<main class="k-page" id="main">
  <h1 class="sr-only">{m.productName()}</h1>
  {#if workspaces.isError}
    <ErrorState error={workspaces.error} onRetry={() => workspaces.refetch()} />
  {:else if workspaces.data && workspaces.data.items.length === 0}
    <Empty title={m.noWorkspaceTitle()} body={m.noWorkspaceBody()} icon="folder" />
  {:else}
    <Loading stage={m.openingWorkspace()} />
  {/if}
</main>
