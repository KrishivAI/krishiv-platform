<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Workspace access, `/w/{ws}/access` (wireframe access.html): People and Groups (membership and the role here),
     Requests (who asks for access) and Who can reach what (may this principal do this, by which chain, and the grants
     of the object). Workspace admins only: anyone else has no menu entry and reads "not found" (X8). Requests is open
     to everybody, on its own: who manages an object answers for it, and who asked reads the answer. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery } from "@tanstack/svelte-query";
  import { getLive } from "#lib/api/live.svelte.ts";
  import "#lib/access/access.css";
  import MembersTab from "#lib/access/MembersTab.svelte";
  import { listRows, memberPagesQuery, rolesQuery } from "#lib/access/model.ts";
  import { accessTab } from "#lib/access/tabs.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as rq from "#lib/i18n/gen/requests.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import AreaHead from "#lib/frame/AreaHead.svelte";
  import { waitingCount } from "#lib/requests/list.ts";
  import { requestsQuery } from "#lib/requests/queries.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  // Loaded when opened: the first view is People (U5's budget).
  const reachTab = () => import("#lib/access/ReachTab.svelte");
  const requestsTab = () => import("#lib/requests/RequestList.svelte");

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  // Both are kept in the address, so a link or a reload opens the same view.
  const tab = $derived(accessTab(page.url.searchParams.get("tab")));
  const object = $derived(page.url.searchParams.get("object") ?? "");
  const mayOpen = $derived(allowed || tab === "requests");
  // Without the other views there are no tabs, and the page has the name of the one view.
  const title = $derived(caps.isFetched && !allowed && tab === "requests" ? rq.listTitle() : m.title());
  // The first pages of the two lists, which their tabs read too. A tab says its number once all of it is read.
  const people = createInfiniteQuery(() => ({ ...memberPagesQuery(ws, "people", ""), enabled: allowed }));
  const groups = createInfiniteQuery(() => ({ ...memberPagesQuery(ws, "groups", ""), enabled: allowed }));
  const roles = createQuery(() => ({ ...rolesQuery(ws), enabled: allowed }));
  const me = createQuery(meQuery);
  const requests = createInfiniteQuery(() => ({
    ...requestsQuery(ws),
    enabled: ACCESS_REQUESTS_SERVED && caps.isFetched && mayOpen,
  }));
  const open = $derived(
    requests.isSuccess && me.data ? waitingCount(requests.data.pages, requests.hasNextPage, me.data.id) : undefined,
  );
  function count(t: "people" | "groups"): number | undefined {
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

  $effect(() => {
    if (!ACCESS_REQUESTS_SERVED || !mayOpen) return;
    return getLive()?.watch(["access_request.create", "access_request.approve", "access_request.decline"]);
  });

  function openObject(of: string) {
    const at = resolve("/(app)/w/[ws]/access", { ws });
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above, with its query string
    void goto(`${at}?tab=reach${of ? `&object=${encodeURIComponent(of)}` : ""}`, { replace: true, reset: false });
  }
</script>

<svelte:head>
  <title>{caps.isSuccess && !mayOpen ? st.notFoundTitle() : title} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if caps.isPending}
    <Loading lines={5} />
  {:else if !mayOpen}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="shield">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <AreaHead
      {ws}
      entry="access"
      current={tab}
      {title}
      lead={tab === "requests" ? rq.listIntro({ ws }) : m.intro({ ws })}
      help={tab === "requests" ? undefined : m.rules()}
      counts={{ people: count("people"), groups: count("groups"), requests: open }}
    />
    <div class="a-panel">
      {#if tab === "reach"}
        <Lazy load={reachTab}>
          {#snippet children(ReachTab)}
            <ReachTab {ws} {object} onobject={openObject} />
          {/snippet}
        </Lazy>
      {:else if tab === "requests"}
        <Lazy load={requestsTab}>
          {#snippet children(RequestList)}
            {#key ws}<RequestList {ws} />{/key}
          {/snippet}
        </Lazy>
      {:else}
        {#key `${ws} ${tab}`}<MembersTab {ws} who={tab} />{/key}
      {/if}
    </div>
  {/if}
</div>
