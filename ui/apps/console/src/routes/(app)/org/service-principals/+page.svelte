<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Service accounts, `/org/service-principals`: what programs, jobs and AI agents sign in with, one row each: how it
     signs in and its role. An AI agent is one that a person or a team answers for. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { AGENT_EVENTS, agentsQuery, ownerName } from "#lib/agents/queries.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/serviceaccounts.ts";
  import AccountRow from "#lib/serviceprincipals/AccountRow.svelte";
  import { SERVICE_PRINCIPAL_EVENTS, SERVICE_TOKEN_EVENTS, TRUST_RULE_EVENTS } from "#lib/serviceprincipals/model.ts";
  import { servicePrincipalsQuery } from "#lib/serviceprincipals/query.ts";
  import { everyRoleQuery } from "#lib/serviceprincipals/roles.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { CreatedToken } from "#lib/tokens/sources.ts";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  /** A longer list has a field to search it. */
  const LONG = 10;

  const accounts = createQuery(() => servicePrincipalsQuery());
  const agents = createQuery(() => agentsQuery());
  const roles = createQuery(() => ({ ...everyRoleQuery, enabled: accounts.data !== undefined }));
  $effect(() =>
    getLive()?.watch([...SERVICE_PRINCIPAL_EVENTS, ...SERVICE_TOKEN_EVENTS, ...TRUST_RULE_EVENTS, ...AGENT_EVENTS]),
  );

  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  const all = $derived(
    [
      ...(accounts.data ?? []).map((account) => ({ id: account.id, name: account.name, account })),
      ...(agents.data ?? []).map((agent) => ({ id: agent.id, name: agent.name, agent })),
    ].sort((a, b) => a.name.localeCompare(b.name)),
  );
  const forbidden = $derived(accounts.error instanceof ApiError && accounts.error.status === 403);
  let search = $state("");
  const long = $derived(all.length > LONG);
  const wanted = $derived(long ? search.trim().toLocaleLowerCase() : "");
  const shown = $derived(all.filter((a) => a.name.toLocaleLowerCase().includes(wanted)));

  const word = (role: string) => (role === "admin" ? m.admin() : role === "operator" ? m.operator() : m.viewer());
  /** Its role; with several workspaces, where it has it. */
  function roleText(id: string): string | undefined {
    const [first, ...more] = roles.data?.held[id] ?? [];
    if (!first) return undefined;
    if (more.length > 0) return m.places({ count: more.length + 1 });
    return roles.data?.count === 1
      ? word(first.role)
      : m.roleIn({ role: word(first.role), workspace: first.workspace });
  }

  // What comes after "New" loads when it is opened, and shows the new token or connects the new account.
  const newAccount = () => import("#lib/serviceprincipals/NewAccount.svelte");
  const tokenWindow = () => import("#lib/tokens/TokenWindow.svelte");
  const connectWindow = () => import("#lib/trustrules/ConnectWindow.svelte");
  type Next = { account: { id: string; name: string }; token?: CreatedToken | undefined };
  let making = $state(false);
  let next = $state.raw<Next | undefined>();

  const open = (id: string) =>
    goto(resolve("/(app)/org/service-principals/[service_principal]", { service_principal: id }));
  function made(account: Next["account"], use: string, token?: CreatedToken) {
    making = false;
    if (use === "agent") void goto(resolve("/(app)/org/agents/[agent]", { agent: account.id }));
    else next = { account, token };
  }
</script>

<svelte:head><title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title></svelte:head>

{#snippet actions()}
  <button type="button" class="k-btn k-btn--primary" onclick={() => (making = true)}>
    <Icon name="plus" /><span class="desk">{m.newShort()}</span><span class="phone">{m.newLong()}</span>
  </button>
{/snippet}

<div class="k-page">
  <PageHead title={m.title()} bar actions={forbidden ? undefined : actions} />

  {#if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if accounts.isLoadingError}
    <ErrorState read error={accounts.error} onRetry={() => accounts.refetch()} />
  {:else if !accounts.data || agents.isPending}
    <Loading lines={4} />
  {:else}
    {#if agents.isLoadingError}
      <ErrorState read error={agents.error} title={m.agentsFailed()} onRetry={() => agents.refetch()} />
    {/if}
    {#if all.length === 0}
      {#if !agents.isLoadingError}<Empty title={m.emptyTitle()} body={m.emptyBody()} icon="key" />{/if}
    {:else}
      {#if long}
        <FilterRow label={m.search()} bind:search searchLabel={m.search()} placeholder={m.searchPlaceholder()} />
      {/if}
      {#if shown.length === 0}
        <Empty title={m.noneTitle()} body={m.noneBody()} icon="search" />
      {:else}
        <ul class="k-list k-list--facts" aria-label={m.title()}>
          {#each shown as one (one.id)}
            {#if "agent" in one}
              {@const suspended = one.agent.state === "suspended"}
              <ListRow
                icon="cpu"
                tone={suspended ? "warn" : undefined}
                name={one.name}
                href={resolve("/(app)/org/agents/[agent]", { agent: one.id })}
                line={suspended ? m.agentSuspended() : m.agent({ owner: ownerName(one.agent) })}
                end={roleText(one.id)}
              />
            {:else}
              <AccountRow account={one.account} role={roleText(one.id)} {now} />
            {/if}
          {/each}
        </ul>
      {/if}
    {/if}
  {/if}
</div>

{#if making}
  <Lazy load={newAccount}>
    {#snippet children(NewAccount)}<NewAccount onmade={made} onclose={() => (making = false)} />{/snippet}
  </Lazy>
{:else if next}
  {@const { account, token } = next}
  {#if token}
    <Lazy load={tokenWindow}>
      {#snippet children(TokenWindow)}
        <TokenWindow {account} ready={token} onclose={() => void open(account.id)} />
      {/snippet}
    </Lazy>
  {:else}
    <Lazy load={connectWindow}>
      {#snippet children(ConnectWindow)}<ConnectWindow {account} onclose={() => void open(account.id)} />{/snippet}
    </Lazy>
  {/if}
{/if}

<style>
  .phone {
    display: none;
  }
  @media (max-width: 767px) {
    .desk {
      display: none;
    }
    .phone {
      display: inline;
    }
  }
</style>
