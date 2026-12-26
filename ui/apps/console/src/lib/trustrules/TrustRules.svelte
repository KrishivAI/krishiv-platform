<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A service principal's trust rules: the form, the table with Set up and Delete (asks once, names the rule), and the
     job's setup for the rule just made or asked for. Rules are made and deleted, never changed. -->
<script lang="ts">
  import "#lib/tokens/tokens.css";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { severalWorkspaces } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/trustrules.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { workspacesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { canText, expiry } from "#lib/tokens/model.ts";
  import {
    claimLines,
    type CreatedTrustRule,
    createTrustRule,
    deleteTrustRule,
    type NewTrustRule,
    ownIssuer,
    providerName,
    ruleName,
    type TrustRule,
    trustRulesQuery,
  } from "#lib/trustrules/model.ts";
  import TrustRuleForm from "#lib/trustrules/TrustRuleForm.svelte";
  import TrustRuleUse from "#lib/trustrules/TrustRuleUse.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const several = $derived(severalWorkspaces() === true);

  let { servicePrincipal }: { servicePrincipal: components["schemas"]["ServicePrincipal"] } = $props();

  const query = $derived(trustRulesQuery(servicePrincipal.id));
  const list = createQuery(() => query);
  const workspaces = createQuery(() => workspacesQuery());
  const client = useQueryClient();
  const id = $props.id();

  const items = $derived(list.data ?? []);
  const names = $derived(new Map((workspaces.data?.items ?? []).map((w) => [w.id, w.name])));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const dateTime = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let formOpen = $state(false);
  let created = $state<CreatedTrustRule | undefined>();
  /** The rule whose setup is shown. */
  let shown = $state<TrustRule | undefined>();

  const create = createMutation(() => ({
    mutationFn: (rule: NewTrustRule) => createTrustRule(servicePrincipal.id, rule),
    onSuccess: (answer: CreatedTrustRule) => {
      created = answer;
      shown = answer.rule;
      formOpen = false;
    },
    onSettled: () => client.invalidateQueries({ queryKey: query.queryKey }),
  }));

  function openForm() {
    created = undefined;
    shown = undefined;
    deletedName = "";
    create.reset();
    formOpen = true;
  }

  // The clock the end column reads.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  let deleting = $state<TrustRule | undefined>();
  let deleteOpen = $state(false);
  let deletedName = $state("");
  let deleteError = $state<{ name: string; error: unknown } | undefined>();
  const remove = createMutation(() => ({
    mutationFn: (rule: TrustRule) => deleteTrustRule(servicePrincipal.id, rule.id),
    onMutate: () => {
      deleteError = undefined;
      deletedName = "";
    },
    onSuccess: (_: void, rule: TrustRule) => {
      deletedName = ruleName(rule);
      if (shown?.id === rule.id) shown = undefined;
      if (created?.rule.id === rule.id) created = undefined;
    },
    onError: (error: unknown, rule: TrustRule) => {
      deleteError = { name: ruleName(rule), error };
    },
    onSettled: () => {
      deleteOpen = false;
      return client.invalidateQueries({ queryKey: query.queryKey });
    },
  }));

  function askDelete(rule: TrustRule) {
    deleting = rule;
    deleteOpen = true;
  }
</script>

<section class="p-section stack" aria-labelledby="{id}-h">
  <div class="t-head">
    <h2 class="t-title"><span id="{id}-h">{m.title()}</span><HelpTip topic={m.title()} help={m.intro()} /></h2>
    {#if !formOpen && !servicePrincipal.deactivated}
      <button class="k-btn k-btn--sm" onclick={openForm}><Icon name="plus" />{m.newRule()}</button>
    {/if}
  </div>
  {#if servicePrincipal.deactivated}<p class="sub">{m.deactivated()}</p>{/if}

  {#if created}
    <div class="k-callout k-callout--ok" role="status">
      <Icon name="check" />{m.created({ name: ruleName(created.rule) })}
    </div>
    {#if created.warning}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{created.warning}</div>
    {/if}
  {/if}
  {#if deletedName}
    <div class="k-callout k-callout--plain" role="status">
      <Icon name="check" />{m.deleted({ name: deletedName })}
    </div>
  {/if}
  {#if deleteError}
    <ErrorState
      error={deleteError.error}
      title={m.deleteFailed({ name: deleteError.name, reason: reason(deleteError.error) })}
    />
  {/if}

  {#if formOpen}
    <TrustRuleForm
      pending={create.isPending}
      error={create.error}
      errorTitle={create.error ? m.createFailed({ reason: reason(create.error) }) : ""}
      onsubmit={(rule) => create.mutate(rule)}
      oncancel={() => (formOpen = false)}
    />
  {/if}
  {#if shown}
    {#key shown.id}
      <TrustRuleUse rule={shown} servicePrincipal={servicePrincipal.id} onclose={() => (shown = undefined)} />
    {/key}
  {/if}

  {#if list.isPending}
    <Loading lines={3} />
  {:else if list.isError}
    <ErrorState error={list.error} onRetry={() => list.refetch()} />
  {:else if items.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="lock" />
  {:else}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel({ name: servicePrincipal.name })}>
      <table class="k-grid k-grid--cards t-rules">
        <thead>
          <tr>
            <th>{m.colTrusts()}</th>
            <th>{m.colClaims()}</th>
            <th>{m.colGives()}</th>
            <th>{m.colLastUsed()}</th>
            <th>{m.colEnds()}</th>
            <th><span class="sr-only">{m.colActions()}</span></th>
          </tr>
        </thead>
        <tbody>
          {#each items as rule (rule.id)}
            {@const name = ruleName(rule)}
            {@const issuer = ownIssuer(rule)}
            {@const ends = rule.expires_at ? expiry(rule.expires_at, now, date) : undefined}
            <tr>
              <td class="lead t-wrap" data-label={m.colTrusts()}>
                {providerName(rule.provider)}
                {#if issuer}<div class="sub t-issuer">{issuer}</div>{/if}
                {#if rule.keys_pasted}<span class="k-badge k-badge--nodot">{m.keysPasted()}</span>{/if}
              </td>
              <td class="t-claims mono" data-label={m.colClaims()}>
                <ul>
                  {#each claimLines(rule) as line (line)}<li>{line}</li>{/each}
                </ul>
              </td>
              <td class="t-wrap" data-label={m.colGives()}>
                {canText(rule, names, several)}, {m.minutesCount({ count: rule.token_minutes })}
              </td>
              <td class="t-wrap" data-label={m.colLastUsed()}>
                {rule.last_used_at ? dateTime.format(new Date(rule.last_used_at)) : m.never()}
              </td>
              <td data-label={m.colEnds()}>
                {#if !ends}{m.noEnd()}{:else if ends.tone === "plain"}{ends.text}{:else}
                  <span class="k-badge {ends.tone === 'soon' ? 'k-badge--warn' : 'k-badge--err'}">{ends.text}</span>
                {/if}
              </td>
              <td data-label={m.colActions()}>
                <div class="t-form-actions">
                  <button
                    class="k-btn k-btn--sm"
                    aria-label={m.setUpName({ name })}
                    onclick={() => ((shown = rule), (formOpen = false))}
                    disabled={create.isPending}
                  >
                    {m.setUp()}
                  </button>
                  <button
                    class="k-btn k-btn--sm"
                    aria-label={m.deleteName({ name })}
                    disabled={remove.isPending}
                    onclick={() => askDelete(rule)}
                  >
                    {m.deleteOne()}
                  </button>
                </div>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</section>

{#if deleting}
  {@const rule = deleting}
  <Confirm
    bind:open={deleteOpen}
    title={m.deleteTitle({ name: ruleName(rule) })}
    action={m.deleteOne()}
    danger
    busy={remove.isPending}
    onconfirm={() => remove.mutate(rule)}
  >
    <p>{m.deleteBody()}</p>
  </Confirm>
{/if}
