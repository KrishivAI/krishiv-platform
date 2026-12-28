<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The workspace area: the frame around every `/w/{ws}` page and the capability report read once (TA5.4). A
     workspace the person cannot see is "not found" (X8). The feature flags of the workspace are read here too: a
     page never waits for them, and a read that fails leaves every flag off. The pages of the
     workspace's Admin area keep their addresses here and are shown with that area's menu to the people who have it. -->
<script lang="ts">
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { onDestroy } from "svelte";
  import { isListed, isNotServed, workspaceHidden } from "#lib/frame/absence.ts";
  import { setFlags } from "#lib/flags.ts";
  import AreaFrame from "#lib/frame/AreaFrame.svelte";
  import { type Area, shownMenu } from "#lib/frame/menu.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { loadPart } from "#lib/nav.ts";
  import { rememberWorkspace } from "#lib/prefs.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { capabilitiesQuery, meQuery, workspaceFlagsQuery, workspacesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let { children } = $props();
  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const workspaces = createQuery(workspacesQuery);
  const values = createQuery(() => ({ ...workspaceFlagsQuery(ws), retry: false }));
  // Before the pages render, so a page never shows one workspace the flags of another.
  $effect.pre(() => setFlags(values.data));
  onDestroy(() => setFlags(undefined));

  $effect(() => {
    if (caps.isSuccess || (isNotServed(caps.error) && listed)) rememberWorkspace(ws);
  });
  // The workspace list decides absence (a listed workspace always renders); a capability 404 inside a listed one
  // means no capabilities are known yet, and the pages show what their own reads return.
  const listed = $derived(workspaces.data ? isListed(workspaces.data.items, ws) : false);
  const hidden = $derived(workspaceHidden(caps.error, workspaces.data, ws));
  // Loaded when it is needed, so the frame does not carry it (U5's 90 KB).
  const hiddenPage = () => import("#lib/frame/Hidden.svelte");

  // The Admin area. Its menu and header are loaded for the people who have it; until then, and if they do not load,
  // the page has the workspace's menu, with Admin as the open entry.
  const me = createQuery(meQuery);
  const ids = $derived(isNotServed(caps.error) ? undefined : (caps.data?.menu ?? []));
  const adminPage = $derived.by(() => {
    const route = page.route.id ?? "";
    if (route === "/(app)/w/[ws]/access" && ACCESS_REQUESTS_SERVED && page.url.searchParams.get("tab") === "requests")
      return false;
    return /^\/\(app\)\/w\/\[ws\]\/(access|usage|audit|settings)(\/|$)/.test(route);
  });
  const inAdmin = $derived(
    adminPage && severalWorkspaces() !== undefined && shownMenu(ids).some((e) => e.id === "admin"),
  );
  let part = $state.raw<typeof import("#lib/frame/admin-area.ts") | undefined>();
  $effect(() => {
    if (!inAdmin || part) return;
    loadPart(() => import("#lib/frame/admin-area.ts")).then(
      (loaded) => (part = loaded),
      () => undefined,
    );
  });
  const area = $derived.by((): Area => {
    if (!inAdmin || !part) return { kind: "workspace", ws };
    const org = me.data?.organization_admin ?? false;
    return {
      kind: "workspace",
      ws,
      menu: part.adminMenu({ ws, ids, org, several: severalWorkspaces() }),
      label: part.adminLabel,
    };
  });
</script>

{#snippet adminHead()}
  {#if part}<part.AdminHead {ws} />{/if}
{/snippet}

{#if hidden}
  {#await hiddenPage() then { default: Hidden }}
    <Hidden />
  {:catch error}
    <main class="k-page" id="main"><ErrorState read {error} /></main>
  {/await}
{:else}
  {#key ws}
    <AreaFrame {area} head={area.kind === "workspace" && area.menu ? adminHead : undefined}>
      {#if caps.isError && !isNotServed(caps.error)}
        <div class="k-page"><ErrorState error={caps.error} onRetry={() => caps.refetch()} /></div>
      {:else}
        {@render children()}
      {/if}
    </AreaFrame>
  {/key}
{/if}
