<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One member of a workspace: what they can reach here, what they did, and for an organization admin their groups. The
     question's object and verb are in the address, so a link opens with the answer. The account itself (state, sign-in,
     name) is changed in the organization's People. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { SvelteURLSearchParams } from "svelte/reactivity";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import "#lib/access/access.css";
  import { kindWord, membersQuery, roleWord, rolesQuery, rows, VERBS } from "#lib/access/model.ts";
  import { api, ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { workspacePage } from "#lib/audit/queries.ts";
  import { NO_FILTERS } from "#lib/audit/search.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { lastSignIn, personQuery, stateWord } from "#lib/people/model.ts";
  import { keys } from "#lib/query.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  // Each is loaded when it is opened (U5's budget).
  const reachTab = () => import("#lib/access/ReachTab.svelte");
  const trail = () => import("#lib/audit/Trail.svelte");
  const giveForm = () => import("#lib/access/GrantDialog.svelte");
  const question = () => import("#lib/computes/Confirm.svelte");

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.principal ?? "");
  const client = useQueryClient();
  const caps = createQuery(() => capabilitiesQuery(ws));
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  const members = createQuery(() => ({ ...membersQuery(ws), enabled: allowed }));
  const roles = createQuery(() => ({ ...rolesQuery(ws), enabled: allowed }));
  const me = createQuery(() => meQuery());

  const member = $derived(members.data?.find((mb) => mb.id === id));
  const row = $derived(member && roles.data ? rows([member], roles.data).find((r) => r.id === id) : undefined);
  const kind = $derived(member?.principal.kind ?? "");
  // The account is an organization admin's to read; nobody else's page asks for it.
  const account = $derived(allowed && kind === "person" && me.data?.organization_admin === true);
  const person = createQuery(() => ({ ...personQuery(id), enabled: account }));
  const missing = $derived((caps.isSuccess && !allowed) || (members.isSuccess && !member));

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

  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const facts = $derived.by(() => {
    if (!member || !row) return [];
    const role = [row.orgAdmin ? "org_admin" : row.role, ...row.also].map(roleWord).join(", ");
    return [
      { label: m.factRole(), value: role },
      member.email
        ? { label: m.factEmail(), value: member.email }
        : { label: m.colKind(), value: kindWord(member.principal.kind) },
      { label: m.factSince(), value: date.format(new Date(member.added_at)) },
      ...(account && person.data
        ? [
            { label: m.factAccount(), value: stateWord(person.data.state) },
            { label: m.factSignIn(), value: lastSignIn(person.data, new Date(), date) },
          ]
        : []),
    ];
  });

  const IDS = ["reach", "activity", "groups"] as const;
  // A team does nothing itself: its members' own pages have what they did.
  const tabs = $derived([
    { id: "reach", label: m.viewReach() },
    ...(kind === "team" ? [] : [{ id: "activity", label: m.viewActivity() }]),
    ...(account
      ? [{ id: "groups", label: m.viewGroups(), ...(person.data ? { count: person.data.teams.length } : {}) }]
      : []),
  ]);
  const asked = $derived(openTab(page.url, IDS));
  const tab = $derived(tabs.some((t) => t.id === asked) ? asked : "reach");
  const DROPS = ["object", "verb", ...Object.keys(NO_FILTERS)];

  const object = $derived(page.url.searchParams.get("object") ?? "");
  const verb = $derived.by(() => {
    const of = page.url.searchParams.get("verb") ?? "";
    return of !== "CREATE" && (VERBS as readonly string[]).includes(of) ? of : "READ";
  });
  function show(query: URLSearchParams, replace: boolean) {
    const at = resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: id });
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above, with its query string
    void goto(`${at}?${query}`, { replace, reset: false });
  }
  function search(to: string) {
    const query = new SvelteURLSearchParams(to);
    query.delete("principal");
    query.set("tab", "activity");
    show(query, false);
  }

  // A new form for each opening. What was given may change the answer below, so the question is asked again.
  let giving = $state(0);
  let giveOpen = $state(false);
  let given = $state(0);
  let done = $state("");
  function give() {
    done = "";
    giving += 1;
    giveOpen = true;
  }

  let leaving = $state(false);
  let leaveOpen = $state(false);
  const leave = createMutation(() => ({
    mutationFn: async (of: { ws: string; id: string }) => {
      await api.DELETE("/api/v1/w/{ws}/members/{principal}", {
        params: { path: { ws: of.ws, principal: of.id } },
      });
    },
    // The list first: this page has nobody to show once the members are read again.
    onSuccess: async (_: unknown, of: { ws: string; id: string }) => {
      await goto(resolve("/(app)/w/[ws]/access", { ws: of.ws }));
      if (of.id === me.data?.id) void client.invalidateQueries({ queryKey: keys.capabilities(of.ws) });
    },
    onSettled: (_d: unknown, _e: unknown, of: { ws: string; id: string }) => {
      leaveOpen = false;
      return Promise.all(
        [
          keys.accessMembers(of.ws),
          keys.accessRoles(of.ws),
          keys.grantAll(of.ws),
          keys.personAll(),
          keys.teamAll(),
        ].map((queryKey) => client.invalidateQueries({ queryKey })),
      );
    },
  }));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
</script>

<svelte:head>
  <title>{missing ? st.notFoundTitle() : (member?.name ?? m.title())} · {ws} · {frame.productName()}</title>
</svelte:head>

<div class="k-page">
  {#if caps.isPending || (allowed && (members.isPending || roles.isPending))}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="shield">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else if members.isError || roles.isError}
    <PageHead title={m.title()} />
    <ErrorState
      read
      error={members.error ?? roles.error}
      onRetry={() => Promise.all([members.refetch(), roles.refetch()])}
    />
  {:else if !member}
    <PageHead title={m.notMemberTitle()} />
    <Empty title={m.notMemberTitle()} body={m.notMemberBody({ ws })} icon="users">
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/access", { ws })}>{m.title()}</a>
      {/snippet}
    </Empty>
  {:else}
    {@const who = { id: member.id, name: member.name }}
    <PageHead title={member.name} back={{ href: resolve("/(app)/w/[ws]/access", { ws }), label: m.title() }}>
      {#snippet actions()}
        <button class="k-btn k-btn--primary" onclick={give}><Icon name="plus" />{m.give()}</button>
        <MoreMenu name={member.name}>
          {#snippet items(close)}
            {#if account}
              <a role="menuitem" href={resolve("/(app)/org/people/[person]", { person: member.id })} onclick={close}>
                {m.openAccount()}
              </a>
            {/if}
            <button
              role="menuitem"
              class="danger"
              disabled={leave.isPending}
              onclick={() => {
                close();
                leaving = true;
                leaveOpen = true;
              }}
            >
              {m.removeFrom({ ws })}
            </button>
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>
    <Facts items={facts} />
    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if leave.isError}
      <ErrorState error={leave.error} title={m.removeFailed({ name: member.name, reason: reason(leave.error) })} />
    {/if}
    <Tabs {tabs} current={tab} label={m.personViews({ name: member.name })} drops={DROPS} />

    <div class="a-panel">
      {#if tab === "reach"}
        <Lazy load={reachTab}>
          {#snippet children(ReachTab)}
            {#key `${ws} ${who.id} ${given}`}
              <ReachTab
                {ws}
                {object}
                {verb}
                person={who}
                onobject={(object, verb) => show(new URLSearchParams({ object, verb }), true)}
              />
            {/key}
          {/snippet}
        </Lazy>
      {:else if tab === "activity"}
        <p class="muted">{m.activityRecorded()}</p>
        <Lazy load={trail}>
          {#snippet children(Trail)}
            {#key `${ws} ${who.id}`}
              <Trail
                scope={ws}
                read={workspacePage(ws)}
                search={page.url.search}
                principal={who.id}
                onnavigate={search}
              />
            {/key}
          {/snippet}
        </Lazy>
      {:else if person.isPending}
        <Loading lines={2} />
      {:else if person.isError}
        <ErrorState read error={person.error} onRetry={() => person.refetch()} />
      {:else if person.data.teams.length === 0}
        <p class="muted">{m.personNoGroups({ name: member.name })}</p>
      {:else}
        <ul class="a-groups" aria-label={m.personGroups({ name: member.name })}>
          {#each [...person.data.teams].sort((a, b) => a.name.localeCompare(b.name)) as t (t.id)}
            <li><a href={resolve("/(app)/org/teams/[team]", { team: t.id })}>{t.name}</a></li>
          {/each}
        </ul>
      {/if}
    </div>

    {#if giving > 0}
      {#key giving}
        <Lazy load={giveForm}>
          {#snippet children(GrantDialog)}
            <GrantDialog
              bind:open={giveOpen}
              {ws}
              object=""
              person={who}
              ongiven={(words) => {
                done = words;
                given += 1;
              }}
            />
          {/snippet}
        </Lazy>
      {/key}
    {/if}
    {#if leaving}
      <Lazy load={question}>
        {#snippet children(Confirm)}
          <Confirm
            bind:open={leaveOpen}
            title={m.removeTitle({ name: who.name, ws })}
            action={m.remove()}
            danger
            busy={leave.isPending}
            onconfirm={() => leave.mutate({ ws, id: who.id })}
          >
            <p>{m.removeBody({ name: who.name })}</p>
          </Confirm>
        {/snippet}
      </Lazy>
    {/if}
  {/if}
</div>
