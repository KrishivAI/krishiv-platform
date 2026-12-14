<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The workspace area: the frame around every `/w/{ws}` page and the capability report read once (TA5.4). A
     workspace the person cannot see is "not found" (X8). -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { isListed, isNotServed, workspaceHidden } from "#lib/frame/absence.ts";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import * as m from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { rememberWorkspace } from "#lib/prefs.ts";
  import { capabilitiesQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let { children } = $props();
  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const workspaces = createQuery(workspacesQuery);

  $effect(() => {
    if (caps.isSuccess || (isNotServed(caps.error) && listed)) rememberWorkspace(ws);
  });
  // The workspace list decides absence (a listed workspace always renders); a capability 404 inside a listed one
  // means no capabilities are known yet, and the pages show what their own reads return.
  const listed = $derived(workspaces.data ? isListed(workspaces.data.items, ws) : false);
  const hidden = $derived(workspaceHidden(caps.error, workspaces.data, ws));
</script>

<svelte:head>
  {#if hidden}<title>{st.notFoundTitle()} · {m.productName()}</title>{/if}
</svelte:head>

{#if hidden}
  <main class="k-page" id="main">
    <h1>{st.notFoundTitle()}</h1>
    <p>{st.notFoundBody()}</p>
    <a class="k-btn" href={resolve("/")}>{m.home()}</a>
  </main>
{:else}
  {#key ws}
    <AreaFrame area={{ kind: "workspace", ws }}>
      {#if caps.isError && !isNotServed(caps.error)}
        <div class="k-page"><ErrorState error={caps.error} onRetry={() => caps.refetch()} /></div>
      {:else}
        {@render children()}
      {/if}
    </AreaFrame>
  {/key}
{/if}
