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
  import { ACCESS_TABS, type AccessTab, membersQuery } from "#lib/access/model.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  // Loaded when opened: the first view is Members (U5's budget).
  const grantsTab = () => import("#lib/access/GrantsTab.svelte");
  const explainTab = () => import("#lib/access/ExplainTab.svelte");

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  const members = createQuery(() => ({ ...membersQuery(ws), enabled: allowed }));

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

  const q = page.url.searchParams;
  const asked = q.get("tab");
  let tab = $state<AccessTab>(ACCESS_TABS.find((t) => t === asked) ?? "members");
  let object = $state(q.get("object") ?? "");
  // What Check access asked for and a "Grant" button hands to Grants: the object, who and the verb.
  let prefill = $state<{ grantee: string; verb: string } | undefined>();

  /** The tab and the object stay in the address, so a link or a reload opens the same view. */
  function remember() {
    const url = new URL(page.url.href);
    if (tab === "members") url.searchParams.delete("tab");
    else url.searchParams.set("tab", tab);
    if (tab === "grants" && object) url.searchParams.set("object", object);
    else url.searchParams.delete("object");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }
  function choose(t: AccessTab) {
    if (t !== "grants") prefill = undefined;
    tab = t;
    remember();
  }
  function tabKey(e: KeyboardEvent) {
    const at = ACCESS_TABS.indexOf(tab);
    const n = ACCESS_TABS.length;
    const to = e.key === "ArrowRight" ? (at + 1) % n : e.key === "ArrowLeft" ? (at + n - 1) % n : -1;
    if (to < 0) return;
    e.preventDefault();
    const t = ACCESS_TABS[to] ?? "members";
    choose(t);
    document.getElementById(`tab-${t}`)?.focus();
  }
  const tabLabel = (t: AccessTab) =>
    t === "members" ? m.tabMembers() : t === "grants" ? m.tabGrants() : m.tabExplain();
  function grantFromExplain(g: { object: string; grantee: string; verb: string }) {
    object = g.object;
    prefill = { grantee: g.grantee, verb: g.verb };
    choose("grants");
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
    <div class="k-page-head">
      <div>
        <h1>{m.title()}</h1>
        <p class="sub">{m.intro({ ws })}</p>
      </div>
    </div>
    <div class="k-tabs" role="tablist" aria-label={m.tabsLabel()}>
      {#each ACCESS_TABS as t (t)}
        <button
          class="k-tab"
          role="tab"
          id="tab-{t}"
          aria-selected={tab === t}
          aria-controls="panel-{t}"
          tabindex={tab === t ? 0 : -1}
          onclick={() => choose(t)}
          onkeydown={tabKey}
        >
          {tabLabel(t)}
          {#if t === "members" && members.data}<span class="count">{members.data.length}</span>{/if}
        </button>
      {/each}
    </div>
    <div id="panel-{tab}" role="tabpanel" aria-labelledby="tab-{tab}" class="a-panel">
      {#if tab === "members"}
        <MembersTab {ws} />
      {:else if tab === "grants"}
        <Lazy load={grantsTab}>
          {#snippet children(GrantsTab)}
            <GrantsTab
              {ws}
              {object}
              {prefill}
              onobject={(o) => {
                object = o;
                remember();
              }}
            />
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
