<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- People or Groups: who is in the workspace and their role here, a page at a time and found by the server; Add
     people (AddMembers.svelte) and Remove (asks first). Changing one's own role or leaving asks too: it may end the
     page. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/access.ts";
  import { keys } from "#lib/query.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { kindWord } from "./members.ts";
  import { listRows, memberPagesQuery, ROLES, roleWord, type Row, rolesQuery, type Who } from "./model.ts";

  let { ws, who }: { ws: string; who: Who } = $props();
  const client = useQueryClient();
  const me = createQuery(() => meQuery());
  let search = $state("");
  let debounced = $state("");
  $effect(() => {
    const next = search.trim();
    const timer = setTimeout(() => (debounced = next), 150);
    return () => clearTimeout(timer);
  });
  const members = createInfiniteQuery(() => memberPagesQuery(ws, who, debounced));
  const roles = createQuery(() => rolesQuery(ws));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  const shown = $derived(
    listRows(
      who,
      members.data?.pages.flatMap((p) => p.items) ?? [],
      roles.data ?? [],
      members.isSuccess && !members.hasNextPage,
      debounced,
    ),
  );
  let done = $state("");
  // Whether `r` is the only one, person or group, with the role admin here (an organization admin is not one).
  const lastAdmin = (r: Row) =>
    r.role === "admin" && roles.isSuccess && !roles.data.some((b) => b.id !== r.id && b.roles.includes("admin"));

  // A membership or a role changes the two lists, what anyone may do here, and the organization's pages of them.
  const refresh = () =>
    Promise.all([
      client.invalidateQueries({ queryKey: keys.accessMembers(ws) }),
      client.invalidateQueries({ queryKey: keys.accessRoles(ws) }),
      client.invalidateQueries({ queryKey: keys.grantAll(ws) }),
      client.invalidateQueries({ queryKey: keys.personAll() }),
      client.invalidateQueries({ queryKey: keys.teamAll() }),
    ]);

  const putRole = async (principal: string, role: string) =>
    body(
      await api.PUT("/api/v1/w/{ws}/role-bindings/{principal}", {
        params: { path: { ws, principal } },
        body: { roles: role === "" ? [] : [role as (typeof ROLES)[number]] },
      }),
    );

  type RoleChange = { row: Row; role: string };
  const setRole = createMutation(() => ({
    mutationFn: ({ row, role }: RoleChange) => putRole(row.id, role),
    onMutate: () => {
      done = "";
    },
    onSuccess: (_: unknown, { row, role }: RoleChange) => {
      done = m.roleChanged({ name: row.name, role: roleWord(role) });
      if (row.id === me.data?.id) void client.invalidateQueries({ queryKey: keys.capabilities(ws) });
    },
    onSettled: refresh,
  }));
  let ownRole = $state<RoleChange | undefined>();
  let ownOpen = $state(false);
  function pickRole(row: Row, select: HTMLSelectElement) {
    const role = select.value;
    // The list says the role once the server has it; until then the select shows what was read.
    select.value = row.role;
    if (role === row.role) return;
    if (row.id === me.data?.id) {
      ownRole = { row, role };
      ownOpen = true;
    } else setRole.mutate({ row, role });
  }

  // The Add dialog is loaded when first opened (U5's budget), and new for each opening.
  let adding = $state(0);
  let addOpen = $state(false);
  const addForm = () => import("./AddMembers.svelte");
  function openAdd() {
    adding += 1;
    addOpen = true;
  }

  // The two questions are loaded when first asked, as the Add dialog is.
  const question = () => import("#lib/computes/Confirm.svelte");
  let leaving = $state<Row | undefined>();
  let leaveOpen = $state(false);
  const leave = createMutation(() => ({
    mutationFn: async (row: Row) => {
      await api.DELETE("/api/v1/w/{ws}/members/{principal}", { params: { path: { ws, principal: row.id } } });
    },
    onMutate: () => {
      done = "";
    },
    onSuccess: (_: void, row: Row) => {
      done = m.removed({ name: row.name });
      if (row.id === me.data?.id) void client.invalidateQueries({ queryKey: keys.capabilities(ws) });
    },
    onSettled: () => {
      leaveOpen = false;
      return refresh();
    },
  }));
</script>

<div class="a-bar">
  <FilterRow label={m.searchLabel()} bind:search searchLabel={m.search()} />
  <button class="k-btn k-btn--primary" onclick={openAdd}><Icon name="plus" />{m.addPeople()}</button>
</div>
{#if done}
  <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
{/if}
{#if setRole.isError}
  <ErrorState
    heading={2}
    error={setRole.error}
    title={m.roleFailed({ name: setRole.variables?.row.name ?? "", reason: reason(setRole.error) })}
  />
{/if}
{#if leave.isError}
  <ErrorState
    heading={2}
    error={leave.error}
    title={m.removeFailed({ name: leave.variables?.name ?? "", reason: reason(leave.error) })}
  />
{/if}

{#if adding > 0}
  {#key adding}
    <Lazy load={addForm}>
      {#snippet children(AddMembers)}
        <AddMembers bind:open={addOpen} {ws} {putRole} {refresh} />
      {/snippet}
    </Lazy>
  {/key}
{/if}

{#if members.isPending || roles.isPending}
  <Loading lines={4} />
{:else if members.isError && !members.isFetchNextPageError}
  <ErrorState heading={2} read error={members.error} onRetry={() => members.refetch()} />
{:else if roles.isError}
  <ErrorState heading={2} read error={roles.error} onRetry={() => roles.refetch()} />
{:else if shown.length === 0 && debounced !== "" && !members.hasNextPage}
  <Empty heading={2} title={m.noneMatchTitle()} body={m.noneMatchBody()} icon="users">
    {#snippet actions()}<button class="k-btn" onclick={() => (search = "")}>{m.clearFilters()}</button>{/snippet}
  </Empty>
{:else if shown.length === 0 && !members.hasNextPage}
  <p class="muted">{who === "groups" ? m.noGroups() : m.noPeople()}</p>
{:else if shown.length > 0}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div
    class="k-grid-wrap"
    tabindex="0"
    role="region"
    aria-label={who === "groups" ? m.groupsLabel() : m.membersLabel()}
  >
    <table class="k-grid k-grid--cards a-members">
      <thead>
        <tr>
          <th>{m.colMember()}</th>
          <th>{m.colKind()}</th>
          <th>{m.colRole()}</th>
          <th><span class="sr-only">{m.colActions()}</span></th>
        </tr>
      </thead>
      <tbody>
        {#each shown as r (r.id)}
          <tr>
            <td class="lead" data-label={m.colMember()}>
              <span class="a-who">
                {#if r.member}
                  <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: r.id })}>{r.name}</a>
                {:else}
                  <span>{r.name}</span>
                {/if}
                {#if r.email}<span class="a-email">{r.email}</span>{/if}
              </span>
            </td>
            <td data-label={m.colKind()}>{kindWord(r.kind)}</td>
            <td data-label={m.colRole()}>
              {#if r.orgAdmin || !r.member || r.through.length > 0}
                {roleWord(r.orgAdmin ? "org_admin" : r.role)}
                {#if r.through.length > 0}
                  <span class="a-email">{m.throughGroups({ groups: r.through.join(", ") })}</span>
                {/if}
              {:else}
                <span class="k-select-wrap">
                  <select
                    class="k-select"
                    aria-label={m.roleOf({ name: r.name })}
                    value={r.role}
                    disabled={setRole.isPending}
                    onchange={(e) => pickRole(r, e.currentTarget)}
                  >
                    <option value="">{roleWord("")}</option>
                    {#each ROLES as role (role)}<option value={role}>{roleWord(role)}</option>{/each}
                    {#if r.role !== "" && !(ROLES as readonly string[]).includes(r.role)}
                      <option value={r.role}>{r.role}</option>
                    {/if}
                  </select><Icon name="cd" small />
                </span>
                {#if r.also.length > 0}
                  <span class="a-email">{m.alsoRoles({ name: r.name, roles: r.also.map(roleWord).join(", ") })}</span>
                {/if}
              {/if}
            </td>
            <td class="a-act" data-label={m.colActions()}>
              {#if r.member && r.through.length === 0}
                <MoreMenu name={r.name}>
                  {#snippet items(close)}
                    <button
                      role="menuitem"
                      class="danger"
                      disabled={leave.isPending}
                      onclick={() => {
                        close();
                        leaving = r;
                        leaveOpen = true;
                      }}
                    >
                      {m.removeFrom()}
                    </button>
                  {/snippet}
                </MoreMenu>
              {/if}
            </td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/if}
{#if members.isSuccess || members.isFetchNextPageError}<More list={members} label={m.showMore()} />{/if}
<dl class="a-levels">
  <dt>{m.roleViewer()}</dt>
  <dd>{m.viewerMeaning()}</dd>
  <dt>{m.roleOperator()}</dt>
  <dd>{m.operatorMeaning()}</dd>
  <dt>{m.roleAdmin()}</dt>
  <dd>{m.adminMeaning()}</dd>
</dl>

{#if leaving}
  {@const r = leaving}
  {@const self = r.id === me.data?.id}
  <Lazy load={question}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={leaveOpen}
        title={self ? m.removeSelfTitle() : m.removeTitle({ name: r.name })}
        action={m.remove()}
        danger
        busy={leave.isPending}
        onconfirm={() => leave.mutate(r)}
      >
        <p>{self ? m.removeSelfBody() : m.removeBody({ name: r.name })}</p>
        {#if lastAdmin(r)}<p>{m.removeLastAdmin()}</p>{/if}
      </Confirm>
    {/snippet}
  </Lazy>
{/if}
{#if ownRole}
  {@const change = ownRole}
  <Lazy load={question}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={ownOpen}
        title={m.ownRoleTitle()}
        action={m.ownRoleAction()}
        danger
        busy={setRole.isPending}
        onconfirm={() => {
          ownOpen = false;
          setRole.mutate(change);
        }}
      >
        <p>{m.ownRoleBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>
{/if}
