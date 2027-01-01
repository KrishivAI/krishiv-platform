<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How a service account signs in: its tokens, and the outside systems that need none. A suspended one gets no new
     way in; what it has can still be removed. Mount it in a `key` block on the account. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as ways from "#lib/i18n/gen/accountways.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { momentText } from "#lib/moment.ts";
  import { joined } from "#lib/settings/joined.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { SOON_DAYS, serviceTokens, type Token, type TokenScope } from "#lib/tokens/sources.ts";
  import {
    deleteTrustRule,
    ownIssuer,
    ruleName,
    ruleTitle,
    type TrustRule,
    trustRulesQuery,
  } from "#lib/trustrules/rules.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { dayText } from "#lib/day.ts";

  let { account, now }: { account: { id: string; name: string; deactivated: boolean }; now: number } = $props();

  const tokenWindow = () => import("#lib/tokens/TokenWindow.svelte");
  const connectWindow = () => import("#lib/trustrules/ConnectWindow.svelte");

  const client = useQueryClient();
  const id = $props.id();
  const tokens = createQuery(() => serviceTokens(account.id).query);
  const rules = createQuery(() => trustRulesQuery(account.id));
  const several = $derived((tokens.data?.length ?? 0) + (rules.data?.length ?? 0) > 1);

  type Shown = { is: "token"; replaces?: Token } | { is: "connect"; rule?: TrustRule };
  let shown = $state.raw<Shown | undefined>();
  const close = () => (shown = undefined);

  const day = (iso: string) => dayText(iso, now, locale(), timeZone());
  const past = (iso?: string | null) => !!iso && Date.parse(iso) <= now;
  const soon = (iso?: string | null) => !!iso && Date.parse(iso) - now < SOON_DAYS * 86_400_000;
  // Which of several is in use is what tells the one to remove.
  const used = (at?: string | null) =>
    !several ? "" : at ? ways.usedWhen({ when: momentText(at, now) }) : ways.notUsed();
  const mayText = (scope: TokenScope) => (scope === "read" ? ways.readOnly() : scope === "run" ? ways.runOnly() : "");
  const tokenLine = (t: Token) =>
    joined([
      !t.expires_at
        ? ways.worksAlways()
        : past(t.expires_at)
          ? ways.ended({ date: day(t.expires_at) })
          : ways.worksUntil({ date: day(t.expires_at) }),
      mayText(t.scope),
      used(t.last_used_at),
    ]);
  const ruleLine = (r: TrustRule) =>
    joined([
      !r.expires_at
        ? ways.worksAlways()
        : past(r.expires_at)
          ? ways.ended({ date: day(r.expires_at) })
          : ways.worksUntil({ date: day(r.expires_at) }),
      mayText(r.scope),
      r.keys_pasted ? ways.pastedKeys() : "",
      used(r.last_used_at),
      ownIssuer(r) ?? "",
    ]);

  // What is asked about stays while its dialog closes.
  let asked = $state.raw<{ is: "token"; of: Token } | { is: "rule"; of: TrustRule } | undefined>();
  let askOpen = $state(false);
  const confirm = () => import("#lib/computes/Confirm.svelte");
  type Asked = NonNullable<typeof asked>;
  const remove = createMutation(() => ({
    mutationFn: (what: Asked) =>
      what.is === "token" ? serviceTokens(account.id).revoke(what.of.id) : deleteTrustRule(account.id, what.of.id),
    onSettled: (_, __, what) =>
      client.invalidateQueries({
        queryKey: what.is === "token" ? serviceTokens(account.id).query.queryKey : trustRulesQuery(account.id).queryKey,
      }),
  }));
  function ask(what: Asked) {
    remove.reset();
    asked = what;
    askOpen = true;
  }
  const askedName = $derived(asked?.is === "token" ? asked.of.name : asked ? ruleName(asked.of) : "");
</script>

{#snippet menu(name: string, what: Asked)}
  <MoreMenu {name}>
    {#snippet items(closeMenu)}
      <button
        type="button"
        role="menuitem"
        class="danger"
        disabled={remove.isPending}
        onclick={() => {
          closeMenu();
          ask(what);
        }}
      >
        {ways.remove()}
      </button>
    {/snippet}
  </MoreMenu>
{/snippet}

{#snippet firstToken()}
  <button type="button" class="k-btn k-btn--ghost" onclick={() => (shown = { is: "token" })}>{ways.make()}</button>
{/snippet}
{#snippet firstRule()}
  <button type="button" class="k-btn k-btn--ghost" onclick={() => (shown = { is: "connect" })}>
    {rules.data?.length ? ways.connectAnother() : ways.connect()}
  </button>
{/snippet}

<section class="k-part" aria-labelledby="{id}-h">
  <div class="k-part-head">
    <h2 id="{id}-h">{ways.signsIn()}</h2>
    {#if tokens.data?.length && !account.deactivated}
      <button type="button" class="k-btn k-btn--ghost" onclick={() => (shown = { is: "token" })}>
        {ways.newToken()}
      </button>
    {/if}
  </div>
  {#if remove.isError}
    <ErrorState
      error={remove.error}
      title={remove.variables?.is === "rule" ? ways.removeRuleFailed() : ways.removeTokenFailed()}
    />
  {/if}
  {#if tokens.isPending || rules.isPending}
    <Loading lines={3} />
  {:else}
    {#if tokens.isLoadingError}
      <ErrorState read error={tokens.error} title={ways.tokensFailed()} onRetry={() => tokens.refetch()} />
    {/if}
    {#if rules.isLoadingError}
      <ErrorState read error={rules.error} title={ways.rulesFailed()} onRetry={() => rules.refetch()} />
    {/if}
    <ul class="k-list k-list--facts" aria-labelledby="{id}-h">
      {#each tokens.data ?? [] as t (t.id)}
        {#snippet end()}
          {#if !account.deactivated}
            <button
              type="button"
              class="k-btn k-btn--ghost"
              aria-label={ways.replaceNamed({ name: t.name })}
              onclick={() => (shown = { is: "token", replaces: t })}
            >
              {ways.replace()}
            </button>
          {/if}
          {@render menu(t.name, { is: "token", of: t })}
        {/snippet}
        <ListRow
          icon="key"
          name={ways.tokenNamed({ name: t.name })}
          line={tokenLine(t)}
          tone={soon(t.expires_at) ? "warn" : undefined}
          {end}
        />
      {:else}
        {#if tokens.data}
          <ListRow
            icon="key"
            name={ways.token()}
            line={ways.notMade()}
            end={account.deactivated ? undefined : firstToken}
          />
        {/if}
      {/each}
      {#each rules.data ?? [] as r (r.id)}
        {@const name = ruleName(r)}
        {#snippet end()}
          <button
            type="button"
            class="k-btn k-btn--ghost"
            aria-label={ways.setUpNamed({ name })}
            onclick={() => (shown = { is: "connect", rule: r })}
          >
            {ways.setUp()}
          </button>
          {@render menu(name, { is: "rule", of: r })}
        {/snippet}
        <ListRow
          icon="code"
          name={ruleTitle(r)}
          line={ruleLine(r)}
          tone={soon(r.expires_at) ? "warn" : undefined}
          {end}
        />
      {/each}
      {#if rules.data && !(account.deactivated && rules.data.length)}
        <ListRow
          icon="code"
          name={ways.outside()}
          line={rules.data.length ? undefined : ways.notConnected()}
          end={account.deactivated ? undefined : firstRule}
        />
      {/if}
    </ul>
  {/if}
</section>

{#if shown?.is === "token"}
  {@const replaces = shown.replaces}
  <Lazy load={tokenWindow}>
    {#snippet children(TokenWindow)}<TokenWindow {account} {replaces} onclose={close} />{/snippet}
  </Lazy>
{:else if shown}
  {@const rule = shown.rule}
  <Lazy load={connectWindow}>
    {#snippet children(ConnectWindow)}<ConnectWindow {account} {rule} onclose={close} />{/snippet}
  </Lazy>
{/if}

{#if asked}
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={askOpen}
        title={asked?.is === "rule"
          ? ways.removeRuleTitle({ name: askedName })
          : ways.removeTokenTitle({ name: askedName })}
        action={ways.remove()}
        danger
        onconfirm={() => {
          askOpen = false;
          if (asked) remove.mutate(asked);
        }}
      >
        <p>{asked?.is === "rule" ? ways.removeRuleBody() : ways.removeTokenBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>{/if}
