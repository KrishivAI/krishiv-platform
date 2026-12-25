<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Workspace access, `/w/{ws}/access` (wireframe access.html): tabs Members
     (membership and the role here), Grants (of one object, all or one principal's) and Explain (may this principal do
     this, and by which chain). Workspace admins only: anyone else has no menu entry and reads "not found" (X8). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import "#lib/access/access.css";
  import MembersTab from "#lib/access/MembersTab.svelte";
  import { ACCESS_TABS } from "#lib/access/model.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  // Loaded when opened: the first view is Members (U5's budget).
  const grantsTab = () => import("#lib/access/GrantsTab.svelte");
  const explainTab = () => import("#lib/access/ExplainTab.svelte");

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));

  $effect(() => {
    if (!allowed) return;
    return getLive()?.watch([
      "grant.create",
      "grant.delete",
      "role_binding.set",
      "workspace.member_add",
      "workspace.member_remove",
    ]);
  });

  const tab = $derived(openTab(page.url, ACCESS_TABS));
  let object = $state(page.url.searchParams.get("object") ?? "");
  // What Explain asked for and a "Grant" button hands to Grants: the object, who and the verb.
  let prefill = $state<{ grantee: string; verb: string } | undefined>();
  $effect(() => {
    if (tab !== "grants") prefill = undefined;
  });

  /** Opens Grants on `of`, which stays in the address, so a link or a reload opens the same view. */
  function openGrants(of: string) {
    object = of;
    const at = resolve("/(app)/w/[ws]/access", { ws });
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above, with its query string
    void goto(`${at}?tab=grants${of ? `&object=${encodeURIComponent(of)}` : ""}`, {
      replace: tab === "grants",
      reset: false,
    });
  }
  function grantFromExplain(g: { object: string; grantee: string; verb: string }) {
    prefill = { grantee: g.grantee, verb: g.verb };
    openGrants(g.object);
  }
</script>

<svelte:head>
  <title>{caps.isSuccess && !allowed ? st.notFoundTitle() : m.title()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if caps.isPending}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="shield">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <AreaHead {ws} entry="access" current={tab} title={m.title()} lead={m.intro({ ws })} help={m.rules()} />
    <div class="a-panel">
      {#if tab === "members"}
        <MembersTab {ws} />
      {:else if tab === "grants"}
        <Lazy load={grantsTab}>
          {#snippet children(GrantsTab)}
            <GrantsTab {ws} {object} {prefill} onobject={openGrants} />
          {/snippet}
        </Lazy>
      {:else}
        <Lazy load={explainTab}>
          {#snippet children(ExplainTab)}
            <ExplainTab {ws} ongrant={grantFromExplain} />
          {/snippet}
        </Lazy>
      {/if}
    </div>
  {/if}
</div>
