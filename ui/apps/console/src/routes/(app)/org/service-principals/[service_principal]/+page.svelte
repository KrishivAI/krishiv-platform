<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One service principal, `/org/service-principals/{service_principal}`: its state and when it was
     made; Rename (a merge patch with `If-Match`, a `412` says someone else changed it, a `409` that another has the
     name); Delete (asks first, `If-Match`; its tokens, roles and grants go with it); its tokens, the secret shown
     once (`Tokens`); its trust rules (`TrustRules`). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/serviceprincipals.ts";
  import * as tk from "#lib/i18n/gen/tokens.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import "#lib/people/people.css";
  import { keys } from "#lib/query.ts";
  import {
    nameProblem,
    nameRefusal,
    type ServicePrincipal,
    SERVICE_PRINCIPAL_EVENTS,
    SERVICE_TOKEN_EVENTS,
    servicePrincipalQuery,
    TRUST_RULE_EVENTS,
  } from "#lib/serviceprincipals/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { serviceTokens } from "#lib/tokens/model.ts";
  import Tokens from "#lib/tokens/Tokens.svelte";
  import TextField from "#lib/agents/TextField.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const spId = $derived(page.params.service_principal ?? "");
  const tab = $derived(page.url.searchParams.get("tab") === "trust-rules" ? "trust-rules" : "tokens");
  const back = { href: resolve("/(app)/org/service-principals"), label: m.title() };
  const one = createQuery(() => servicePrincipalQuery(spId));
  const client = useQueryClient();
  const id = $props.id();

  $effect(() => getLive()?.watch([...SERVICE_PRINCIPAL_EVENTS, ...SERVICE_TOKEN_EVENTS, ...TRUST_RULE_EVENTS]));

  const s = $derived(one.data);
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const forbidden = $derived(one.error instanceof ApiError && one.error.status === 403);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));

  let done = $state("");

  // Rename: the name only, based on the version read when the form opened (`base`). A 412 reads it again, says so
  // and bases the typed name, which stays, on that read.
  let renaming = $state(false);
  let base = $state<ServicePrincipal | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = 0;
  type Rename = { one: ServicePrincipal; name: string; form: number };
  const rename = createMutation(() => ({
    mutationFn: async ({ one, name }: Rename) =>
      body(
        await api.PATCH("/api/v1/org/service-principals/{service_principal}", {
          params: { path: { service_principal: one.id }, header: ifMatch(one.version) },
          body: { name },
        }),
      ),
    onMutate: () => {
      stale = false;
      done = "";
    },
    onSuccess: (updated: ServicePrincipal, { form }: Rename) => {
      client.setQueryData(keys.servicePrincipal(updated.id), updated);
      // A form opened again on this holder while the save was in flight saves on top of it, not of the read before.
      if (base?.id === updated.id) base = updated;
      if (spId !== updated.id) return;
      if (form === opened) renaming = false;
      done = m.renamed({ name: updated.name });
    },
    onError: async (error: unknown, { one }: Rename) => {
      if (!(error instanceof ApiError && error.status === 412) || spId !== one.id) return;
      stale = true;
      try {
        const fresh = await client.fetchQuery({ ...servicePrincipalQuery(one.id), staleTime: 0 });
        if (base?.id === fresh.id) base = fresh;
      } catch {
        // Not read again: the next save sends the old version and is refused the same way.
      }
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
  }));

  const renameRefused = $derived(rename.isError ? nameRefusal(rename.error, rename.variables?.name ?? "") : undefined);

  function openRename() {
    if (!s) return;
    base = s;
    newName = s.name;
    nameError = "";
    stale = false;
    rename.reset();
    opened += 1;
    renaming = true;
  }

  function submitRename() {
    const from = base;
    if (!from) return;
    const problem = nameProblem(newName);
    nameError = problem ?? "";
    if (problem) return;
    if (newName.trim() === from.name) {
      renaming = false;
      return;
    }
    rename.mutate({ one: from, name: newName.trim(), form: opened });
  }

  // Delete asks once; a 412 (changed since read) says so and reads it again.
  let deleteOpen = $state(false);
  let deleteStale = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async (one: ServicePrincipal) => {
      await api.DELETE("/api/v1/org/service-principals/{service_principal}", {
        params: { path: { service_principal: one.id }, header: ifMatch(one.version) },
      });
    },
    onMutate: () => {
      deleteStale = false;
      done = "";
    },
    onSuccess: async (_: void, one: ServicePrincipal) => {
      deleteOpen = false;
      client.removeQueries({ queryKey: keys.servicePrincipal(one.id) });
      // Back to the list only from the deleted one's own page, not from another opened meanwhile.
      if (spId === one.id) await goto(resolve("/(app)/org/service-principals"));
    },
    onError: (error: unknown, one: ServicePrincipal) => {
      if (spId !== one.id) return;
      deleteOpen = false;
      if (error instanceof ApiError && error.status === 412) deleteStale = true;
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
  }));

  // Another service principal's page (same route, no remount): nothing of the one left carries over to it, neither a
  // rename draft nor what a rename or a delete there answered (each mutation's own callbacks check the holder too).
  let holder = untrack(() => spId);
  $effect(() => {
    if (spId === holder) return;
    holder = spId;
    renaming = false;
    newName = "";
    base = undefined;
    nameError = "";
    stale = false;
    done = "";
    deleteOpen = false;
    deleteStale = false;
    untrack(() => {
      rename.reset();
      remove.reset();
    });
  });
</script>

<svelte:head>
  <title>{s?.name ?? m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>
{#snippet tabs()}
  {@const here = resolve("/(app)/org/service-principals/[service_principal]", { service_principal: spId })}
  <a class="k-tab" href={here} aria-current={tab === "tokens" ? "page" : undefined}>{m.tokens()}</a>
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
  <a class="k-tab" href="{here}?tab=trust-rules" aria-current={tab === "trust-rules" ? "page" : undefined}>
    {m.trustRules()}
  </a>
{/snippet}

<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} {back} />
    <Empty heading={2} title={m.notFoundTitle()} body={m.notFoundBody()} icon="key">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/org/service-principals")}>
          {m.backToList()}
        </a>{/snippet}
    </Empty>
  {:else if forbidden}
    <PageHead title={m.title()} {back} />
    <Empty heading={2} title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if one.isError && !s}
    <PageHead title={m.title()} {back} />
    <ErrorState error={one.error} onRetry={() => one.refetch()} />
  {:else if !s}
    <PageHead title={m.title()} {back} />
    <Loading lines={5} />
  {:else}
    <PageHead
      title={s.name}
      {back}
      lead={m.madeOn({ date: date.format(Date.parse(s.created_at)) })}
      {tabs}
      tabsLabel={m.views()}
    >
      {#snippet badge()}
        <span class="k-badge {s.deactivated ? 'k-badge--nodot' : 'k-badge--ok'}">
          {s.deactivated ? m.stateDeactivated() : m.stateActive()}
        </span>
      {/snippet}
      {#snippet actions()}
        <button class="k-btn" onclick={openRename}>{m.rename()}</button>
        <MoreMenu name={s.name}>
          {#snippet items(close)}
            <button
              type="button"
              role="menuitem"
              class="danger"
              disabled={remove.isPending}
              onclick={() => {
                close();
                deleteOpen = true;
              }}
            >
              {m.deleteOne()}
            </button>
          {/snippet}
        </MoreMenu>
      {/snippet}
    </PageHead>

    <!-- A later read that fails leaves the page as it is: a secret in Tokens is shown only once. -->
    {#if one.isError}
      <ErrorState error={one.error} onRetry={() => one.refetch()} />
    {/if}
    {#if done}
      <div class="k-callout k-callout--plain" role="status"><Icon name="check" />{done}</div>
    {/if}
    {#if deleteStale}
      <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{m.deleteStale({ name: s.name })}</div>
    {:else if remove.isError && remove.variables?.id === s.id}
      <!-- By the id it was sent for: the reset on a change of holder is not the only guard. -->
      <ErrorState error={remove.error} title={m.deleteFailed({ name: s.name, reason: reason(remove.error) })} />
    {/if}

    <section class="p-section" aria-labelledby="{id}-t" hidden={tab !== "tokens"}>
      {#key s.id}
        <Tokens
          source={serviceTokens(s.id)}
          texts={{
            scopeHelp: m.tokenScopeHelp(),
            allWorkspaces: m.tokenAllWorkspaces(),
            emptyTitle: m.tokensEmptyTitle(),
            emptyBody: m.tokensEmptyBody(),
            listLabel: m.tokensLabel({ name: s.name }),
          }}
          level={3}
        >
          {#snippet head({ open, formOpen, ready })}
            <div class="t-head">
              <h2 id="{id}-t">{m.tokens()}</h2>
              {#if !formOpen}
                <button class="k-btn k-btn--sm" disabled={!ready} onclick={open}>
                  <Icon name="plus" />{tk.newToken()}
                </button>
              {/if}
            </div>
          {/snippet}
        </Tokens>
      {/key}
    </section>

    <!-- Both tabs stay on the page: a secret or a rule's setup that was just made is still there on the way back. -->
    <div hidden={tab !== "trust-rules"}>
      {#await import("#lib/trustrules/TrustRules.svelte")}
        <Loading lines={3} />
      {:then { default: TrustRules }}
        {#key s.id}<TrustRules servicePrincipal={s} />{/key}
      {:catch error}
        <ErrorState {error} />
      {/await}
    </div>

    <FormDialog
      bind:open={renaming}
      title={m.rename()}
      action={rename.isPending ? m.saving() : m.save()}
      busy={rename.isPending}
      onsubmit={submitRename}
    >
      {#snippet notice()}
        {#if stale}
          <div class="k-callout k-callout--warn" role="alert">
            <Icon name="warn" />{m.renameStale({ name: s.name })}
          </div>
        {:else if renameRefused}
          <div class="k-callout k-callout--warn" role="alert"><Icon name="warn" />{renameRefused}</div>
        {:else if rename.isError}
          <ErrorState error={rename.error} title={m.renameFailed({ reason: reason(rename.error) })} />
        {/if}
      {/snippet}
      <TextField bind:value={newName} label={m.renameLabel()} help={m.nameHelp()} error={nameError} />
    </FormDialog>

    <Confirm
      bind:open={deleteOpen}
      title={m.deleteTitle({ name: s.name })}
      action={m.deleteOne()}
      danger
      busy={remove.isPending}
      onconfirm={() => remove.mutate(s)}
    >
      <p>{m.deleteBody()}</p>
    </Confirm>
  {/if}
</div>
