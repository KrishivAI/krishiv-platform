<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Workspace access, `/w/{ws}/access` (wireframe access.html): People and Groups (membership and the role here) and
     Who can reach what (may this principal do this, by which chain, and the grants of the object). Workspace admins
     only: anyone else has no menu entry and reads "not found" (X8). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import "#lib/access/access.css";
  import MembersTab from "#lib/access/MembersTab.svelte";
  import { ACCESS_TABS, type AccessTab, accessTab, listRows, memberPagesQuery, rolesQuery } from "#lib/access/model.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  // Loaded when opened: the first view is People (U5's budget).
  const reachTab = () => import("#lib/access/ReachTab.svelte");

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  // The first pages of the two lists, which their tabs read too. A tab says its number once all of it is read.
  const people = createInfiniteQuery(() => ({ ...memberPagesQuery(ws, "people", ""), enabled: allowed }));
  const groups = createInfiniteQuery(() => ({ ...memberPagesQuery(ws, "groups", ""), enabled: allowed }));
  const roles = createQuery(() => ({ ...rolesQuery(ws), enabled: allowed }));
  function count(t: AccessTab): number | undefined {
    if (t === "reach") return undefined;
    const list = t === "groups" ? groups : people;
    if (!list.isSuccess || list.hasNextPage || !roles.isSuccess) return undefined;
    return listRows(
      t,
      list.data.pages.flatMap((p) => p.items),
      roles.data,
      true,
      "",
    ).length;
  }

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
  let tab = $state<AccessTab>(accessTab(q.get("tab")));
  let object = $state(q.get("object") ?? "");

  /** The tab and the object stay in the address, so a link or a reload opens the same view. */
  function remember() {
    const url = new URL(page.url.href);
    if (tab === "people") url.searchParams.delete("tab");
    else url.searchParams.set("tab", tab);
    if (tab === "reach" && object) url.searchParams.set("object", object);
    else url.searchParams.delete("object");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${url.search}`, { replace: true, shallow: true });
  }
  function choose(t: AccessTab) {
    tab = t;
    remember();
  }
  function tabKey(e: KeyboardEvent) {
    const at = ACCESS_TABS.indexOf(tab);
    const n = ACCESS_TABS.length;
    const to = e.key === "ArrowRight" ? (at + 1) % n : e.key === "ArrowLeft" ? (at + n - 1) % n : -1;
    if (to < 0) return;
    e.preventDefault();
    const t = ACCESS_TABS[to] ?? "people";
    choose(t);
    document.getElementById(`tab-${t}`)?.focus();
  }
  const tabLabel = (t: AccessTab) => (t === "people" ? m.tabPeople() : t === "groups" ? m.tabGroups() : m.tabReach());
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
    <PageHead title={m.title()} lead={m.lead({ ws })} help={m.help()} />
    <div class="k-tabs a-tabs" role="tablist" aria-label={m.tabsLabel()}>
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
          {#if count(t) !== undefined}<span class="count">{count(t)}</span>{/if}
        </button>
      {/each}
    </div>
    <div id="panel-{tab}" role="tabpanel" aria-labelledby="tab-{tab}" class="a-panel">
      {#if tab === "reach"}
        <Lazy load={reachTab}>
          {#snippet children(ReachTab)}
            <ReachTab
              {ws}
              {object}
              onobject={(o) => {
                object = o;
                remember();
              }}
            />
          {/snippet}
        </Lazy>
      {:else}
        {#key `${ws} ${tab}`}<MembersTab {ws} who={tab} />{/key}
      {/if}
    </div>
  {/if}
</div>
