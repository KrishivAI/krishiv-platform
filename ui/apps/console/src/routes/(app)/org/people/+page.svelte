<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The people of the organization, `/org/people`: one row each with when they last signed in and their role; whoever asks
     for access is answered here. A person's page holds everything that can be changed about them. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQueries, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import { REQUEST_EVENTS, requestsKey } from "#lib/frame/waits.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/peoplelist.ts";
  import * as seen from "#lib/i18n/gen/personseen.ts";
  import * as tabs from "#lib/i18n/gen/peopletabs.ts";
  import { filterPeople, workspaceRoles } from "#lib/people/model.ts";
  import { placesOf } from "#lib/people/places.ts";
  import PeopleTabs from "#lib/people/PeopleTabs.svelte";
  import { seenText } from "#lib/people/seen.ts";
  import SeenLine from "#lib/people/SeenLine.svelte";
  import { PEOPLE_TEAM_EVENTS, peopleQuery, type Person } from "#lib/people/state.ts";
  import { waiting } from "#lib/requests/list.ts";
  import type { AccessRequest } from "#lib/requests/queries.ts";
  import { meQuery } from "#lib/session.ts";
  import { askedLevel } from "#lib/share/levels.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { teamsQuery } from "#lib/teams/query.ts";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  /** A longer list has a field to search it, and shows whoever waits for an answer first. */
  const LONG = 10;

  const client = useQueryClient();
  const list = createQuery(() => peopleQuery());
  const teams = createQuery(() => teamsQuery());
  const me = createQuery(meQuery);
  $effect(() => getLive()?.watch([...PEOPLE_TEAM_EVENTS, ...REQUEST_EVENTS]));

  const people = $derived(list.data ?? []);
  const forbidden = $derived(list.error instanceof ApiError && list.error.status === 403);
  // A minute's tick, so that "today" is "yesterday" past midnight while the page is open.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  // The requests of every workspace the caller is in: no other shows them. One that cannot be read hides nobody: its rows say less.
  const mine = $derived(people.find((p) => p.id === me.data?.id));
  const places = $derived(mine && teams.data ? placesOf(mine, teams.data) : []);
  const several = $derived(severalWorkspaces() === true || places.length > 1);
  const asking = createQueries(() => ({
    queries: places.map((w) => ({
      queryKey: [...requestsKey(w.id), "~open"] as const,
      queryFn: async () => {
        const items: AccessRequest[] = [];
        let page_token: string | undefined;
        // Every page: the list is newest first and has the answered ones too, so an old open one can be on the last.
        // No larger page: the server reads 1,000 rows for an answer, and names a next page only when it found more
        // than the page holds.
        do {
          const answer = body(
            await api.GET("/api/v1/w/{ws}/access-requests", {
              params: { path: { ws: w.id }, query: { ...(page_token && { page_token }) } },
            }),
          );
          items.push(...answer.items);
          page_token = answer.next_page_token ?? undefined;
        } while (page_token);
        return items;
      },
    })),
  }));
  type Asked = { ws: string; place: string; request: AccessRequest };
  let answered = $state.raw<readonly string[]>([]);
  /** The oldest open request of each person; none before it is known whether its workspace has to be named. */
  const requests = $derived.by(() => {
    const first: Record<string, Asked> = {};
    if (!me.data || severalWorkspaces() === undefined) return first;
    for (const [i, w] of places.entries())
      for (const request of waiting(asking[i]?.data ?? [], me.data.id)) {
        if (answered.includes(request.id)) continue;
        const known = first[request.requester.id]?.request;
        if (!known || Date.parse(request.created_at) < Date.parse(known.created_at))
          first[request.requester.id] = { ws: w.id, place: w.name, request };
      }
    return first;
  });

  let search = $state("");
  const long = $derived(people.length > LONG);
  const shown = $derived.by(() => {
    const found = filterPeople(people, long ? search : "");
    return long ? [...found.filter((p) => requests[p.id]), ...found.filter((p) => !requests[p.id])] : found;
  });

  function wants({ request: r, place }: Asked): string {
    const text = wanted(r);
    return several ? m.asksIn({ text, workspace: place }) : text;
  }
  function wanted(r: AccessRequest): string {
    const level = askedLevel(r.object, r.verbs);
    if (level === "edit") return m.asksChange({ name: r.name });
    if (level === "run" || level === "use") return m.asksRun({ name: r.name });
    return level === "view" ? m.asksRead({ name: r.name }) : m.asksOther({ name: r.name });
  }
  function role(p: Person): string | undefined {
    const [first, ...others] = workspaceRoles(p, teams.data, several, false);
    if (!first) return undefined;
    return others.length > 0 ? m.andMore({ first: first.text, count: others.length }) : first.text;
  }

  // The windows are read with their first opening, and Invite then stays with what was typed.
  let inviteOpen = $state(false);
  let inviteUsed = $state(false);
  const invite = () => import("#lib/people/Invite.svelte");
  const decide = () => import("#lib/people/RequestWindow.svelte");
  let deciding = $state.raw<Asked>();
  let said = $state.raw<{ text: string; partly: boolean }>();
</script>

<svelte:head><title>{tabs.people()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet actions()}
  <button
    class="k-btn k-btn--primary"
    onclick={() => {
      said = undefined;
      inviteUsed = true;
      inviteOpen = true;
    }}
  >
    <Icon name="plus" />{m.invite()}
  </button>
{/snippet}
{#snippet tabrow()}<PeopleTabs side="people" />{/snippet}

<div class="k-page">
  <PageHead
    title={tabs.people()}
    bar
    actions={forbidden ? undefined : actions}
    tabs={tabrow}
    tabsLabel={tabs.label()}
  />

  <div role="status">
    {#if said}
      <div class={["k-callout", said.partly ? "k-callout--warn" : "k-callout--plain"]}>
        <Icon name={said.partly ? "warn" : "check"} />
        <p>{said.text}</p>
      </div>
    {/if}
  </div>

  {#if list.isPending}
    <Loading lines={4} />
  {:else if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if list.isLoadingError}
    <ErrorState read error={list.error} onRetry={() => list.refetch()} />
  {:else if people.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="users" />
  {:else}
    {#if long}<FilterRow label={m.find()} bind:search searchLabel={m.find()} placeholder={m.findPlaceholder()} />{/if}
    {#if shown.length === 0}
      <Empty title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="search" />
    {:else}
      <ul class={["k-list k-list--facts", !long && "k-list--tabs"]} aria-label={tabs.people()}>
        {#each shown as p (p.id)}
          {@const asked = requests[p.id]}
          {#snippet line()}
            {#if asked}{wants(asked)}{:else}<SeenLine email={p.email} seen={seenText(p, now)} />{/if}
          {/snippet}
          {#snippet answer()}
            <button
              class="k-btn k-btn--ghost"
              aria-label={m.decideFor({ name: p.name })}
              onclick={() => {
                said = undefined;
                deciding = asked;
              }}
            >
              {m.decide()}
            </button>
          {/snippet}
          <ListRow
            person
            name={p.id === me.data?.id ? seen.you({ name: p.name }) : p.name}
            href={resolve("/(app)/org/people/[person]", { person: p.id })}
            {line}
            end={asked ? answer : role(p)}
          />
        {/each}
      </ul>
    {/if}
  {/if}
</div>

{#if inviteUsed}
  <Lazy load={invite}>{#snippet children(Invite)}<Invite bind:open={inviteOpen} />{/snippet}</Lazy>
{/if}
{#if deciding}
  {@const { ws, place, request } = deciding}
  <Lazy load={decide}>
    {#snippet children(RequestWindow)}
      <RequestWindow
        {ws}
        place={several ? place : undefined}
        {request}
        {now}
        onanswer={(text, partly) => {
          answered = [...answered, request.id];
          said = { text, partly };
          void client.invalidateQueries({ queryKey: requestsKey(ws) });
        }}
        onclose={() => (deciding = undefined)}
      />
    {/snippet}
  </Lazy>
{/if}
