<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One member of a workspace: what they can reach here, what they did, and for an organization admin their groups. The
     question's object and verb are in the address, so a link opens with the answer. The account itself (state, sign-in,
     name) is changed in the organization's People. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import "#lib/access/access.css";
  import { kindWord, membersQuery } from "#lib/access/members.ts";
  import { roleWord, rolesQuery, rows, VERBS } from "#lib/access/model.ts";
  import { api, ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { NO_FILTERS } from "#lib/audit/search.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { lastSignIn, personQuery, stateTone, stateWord } from "#lib/people/state.ts";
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
  const trail = () => import("#lib/audit/WorkspaceTrail.svelte");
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
  // In the workspace only through a group: there is no membership of its own to remove.
  const own = $derived(row?.through.length === 0);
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
  // The strip names this many groups and counts the others: the Groups tab has them all.
  const FACT_GROUPS = 2;
  const byName = <T extends { name: string }>(list: readonly T[]) =>
    [...list].sort((a, b) => a.name.localeCompare(b.name));
  const facts = $derived.by(() => {
    if (!member || !row) return [];
    const role = [row.orgAdmin ? "org_admin" : row.role, ...row.also].map(roleWord).join(", ");
    const groups = person.data ? byName(person.data.teams).map((t) => t.name) : [];
    const more = groups.length - FACT_GROUPS;
    return [
      {
        label: m.factRole(),
        value: row.through.length > 0 ? m.factRoleThrough({ role, groups: row.through.join(", ") }) : role,
      },
      ...(account && groups.length > 0
        ? [{ label: m.viewGroups(), value: groups.slice(0, FACT_GROUPS).join(", ") + (more > 0 ? ` +${more}` : "") }]
        : []),
      ...(account && person.data ? [{ label: m.factSignIn(), value: lastSignIn(person.data, new Date(), date) }] : []),
      member.email
        ? { label: m.factEmail(), value: member.email }
        : { label: m.colKind(), value: kindWord(member.principal.kind) },
      { label: m.factSince(), value: date.format(new Date(member.added_at)) },
    ];
  });

  const IDS = ["reach", "groups", "activity"] as const;
  // A team does nothing itself: its members' own pages have what they did.
  const tabs = $derived([
    { id: "reach", label: m.viewReach() },
    ...(account
      ? [{ id: "groups", label: m.viewGroups(), ...(person.data ? { count: person.data.teams.length } : {}) }]
      : []),
    ...(kind === "team" ? [] : [{ id: "activity", label: m.viewActivity() }]),
  ]);
  const asked = $derived(openTab(page.url, IDS));
  const tab = $derived(tabs.some((t) => t.id === asked) ? asked : "reach");
  const DROPS = ["object", "verb", "record", ...Object.keys(NO_FILTERS)];

  const object = $derived(page.url.searchParams.get("object") ?? "");
  const verb = $derived.by(() => {
    const of = page.url.searchParams.get("verb") ?? "";
    return of !== "CREATE" && (VERBS as readonly string[]).includes(of) ? of : "READ";
  });
  const at = $derived(resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: id }));
  function show(query: URLSearchParams, replace: boolean) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above, with its query string
    void goto(`${at}?${query}`, { replace, reset: false });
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
          keys.servicePrincipalAll(),
        ].map((queryKey) => client.invalidateQueries({ queryKey })),
      );
    },
  }));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
</script>

<svelte:head>
  <title>{missing ? frame.notFoundTitle() : (member?.name ?? m.title())} · {inWorkspace(ws)}{frame.productName()}</title
  >
</svelte:head>

<div class="k-page">
  {#if caps.isPending || (allowed && (members.isPending || roles.isPending))}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{frame.notFoundTitle()}</h1></div>
    <Empty title={frame.notFoundTitle()} body={frame.notFoundBody()} icon="shield" heading={2}>
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else if members.isError || roles.isError}
    <PageHead title={m.title()} />
    <ErrorState
      heading={2}
      read
      error={members.error ?? roles.error}
      onRetry={() => Promise.all([members.refetch(), roles.refetch()])}
    />
  {:else if !member}
    <PageHead title={m.notMemberTitle()} />
    <Empty title={m.notMemberTitle()} body={m.notMemberBody()} icon="users" heading={2}>
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/access", { ws })}>{m.title()}</a>
      {/snippet}
    </Empty>
  {:else}
    {@const who = { id: member.id, name: member.name }}
    <PageHead title={member.name} back={{ href: resolve("/(app)/w/[ws]/access", { ws }), label: m.title() }}>
      {#snippet badge()}
        {#if account && person.data}
          <span class="k-badge k-badge--{stateTone(person.data.state)}">{stateWord(person.data.state)}</span>
        {/if}
      {/snippet}
      {#snippet actions()}
        <button class="k-btn k-btn--primary" onclick={give}><Icon name="plus" />{m.give()}</button>
        {#if account || own}
          <MoreMenu name={member.name}>
            {#snippet items(close)}
              {#if account}
                <a role="menuitem" href={resolve("/(app)/org/people/[person]", { person: member.id })} onclick={close}>
                  {m.openAccount()}
                </a>
              {/if}
              {#if own}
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
                  {m.removeFrom()}
                </button>
              {/if}
            {/snippet}
          </MoreMenu>
        {/if}
      {/snippet}
    </PageHead>
    <Facts items={facts} />
    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if leave.isError}
      <ErrorState
        heading={2}
        error={leave.error}
        title={m.removeFailed({ name: member.name, reason: reason(leave.error) })}
      />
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
              <Trail {ws} path={at} keep={{ tab: "activity" }} principal={who.id} />
            {/key}
          {/snippet}
        </Lazy>
      {:else if person.isPending}
        <Loading lines={2} />
      {:else if person.isError}
        <ErrorState heading={2} read error={person.error} onRetry={() => person.refetch()} />
      {:else if person.data.teams.length === 0}
        <p class="muted">{m.personNoGroups({ name: member.name })}</p>
      {:else}
        <ul class="a-groups" aria-label={m.personGroups({ name: member.name })}>
          {#each byName(person.data.teams) as t (t.id)}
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
            title={m.removeTitle({ name: who.name })}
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
