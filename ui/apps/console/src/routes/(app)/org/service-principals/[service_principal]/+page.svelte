<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One service principal, `/org/service-principals/{service_principal}`: its state and when it was
     created; Rename (a merge patch with `If-Match`, a `412` says someone else changed it, a `409` that another has the
     name); Delete (asks first, `If-Match`; its tokens, roles and grants go with it);
     Suspend (asks first: its tokens are deleted) and Reactivate; the workspaces it has a role in; its tokens, the
     secret shown once (`Tokens`); its trust rules (`TrustRules`). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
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
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { serviceTokens } from "#lib/tokens/model.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const spId = $derived(page.params.service_principal ?? "");
  const TABS = ["trust-rules", "access"];
  const tab = $derived(TABS.find((t) => t === page.url.searchParams.get("tab")) ?? "tokens");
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

  const trustRules = () => import("#lib/trustrules/TrustRules.svelte");
  const access = () => import("#lib/serviceprincipals/Access.svelte");

  let done = $state("");

  // Rename: the name only, based on the version read when the form opened (`base`). A 412 reads it again, says so
  // and bases the typed name, which stays, on that read.
  let renaming = $state(false);
  let base = $state<ServicePrincipal | undefined>();
  let newName = $state("");
  let nameError = $state("");
  let stale = $state(false);
  // Each opening of the form has its own number; a save carries the one it was sent from.
  let opened = $state(0);
  const forms = () => import("#lib/ui/forms.ts");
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
  // Delete or Suspend was asked once: their dialogs are loaded then.
  let asked = $state(false);
  const confirm = () => import("#lib/computes/Confirm.svelte");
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

  // Suspend asks once, as its tokens are deleted; Reactivate needs no question.
  let suspendOpen = $state(false);
  type Change = { one: ServicePrincipal; suspend: boolean };
  const change = createMutation(() => ({
    mutationFn: async ({ one, suspend }: Change) => {
      const params = { path: { service_principal: one.id } };
      return body<ServicePrincipal>(
        suspend
          ? await api.POST("/api/v1/org/service-principals/{service_principal}:deactivate", { params })
          : await api.POST("/api/v1/org/service-principals/{service_principal}:reactivate", { params }),
      );
    },
    onMutate: () => {
      deleteStale = false;
      done = "";
    },
    onSuccess: (updated: ServicePrincipal, { suspend }: Change) => {
      client.setQueryData(keys.servicePrincipal(updated.id), updated);
      if (spId !== updated.id) return;
      done = suspend ? m.suspended({ name: updated.name }) : m.reactivated({ name: updated.name });
    },
    onSettled: async (_: ServicePrincipal | undefined, __: unknown, { one }: Change) => {
      if (spId === one.id) suspendOpen = false;
      await Promise.all([
        client.invalidateQueries({ queryKey: keys.servicePrincipalAll() }),
        client.invalidateQueries({ queryKey: keys.serviceTokens(one.id) }),
      ]);
    },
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
    suspendOpen = false;
    untrack(() => {
      change.reset();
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
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `here` is resolved -->
  <a class="k-tab" href="{here}?tab=access" aria-current={tab === "access" ? "page" : undefined}>{m.access()}</a>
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
        {#if s.deactivated}
          <button class="k-btn" disabled={change.isPending} onclick={() => change.mutate({ one: s, suspend: false })}>
            {m.reactivate()}
          </button>
        {:else}
          <button
            class="k-btn"
            disabled={change.isPending}
            onclick={() => {
              asked = true;
              suspendOpen = true;
            }}
          >
            {m.suspend()}
          </button>
        {/if}
        <MoreMenu name={s.name}>
          {#snippet items(close)}
            <button
              type="button"
              role="menuitem"
              class="danger"
              disabled={remove.isPending}
              onclick={() => {
                close();
                asked = true;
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
    {#if change.isError}
      {@const args = { name: s.name, reason: reason(change.error) }}
      <ErrorState
        error={change.error}
        title={change.variables?.suspend ? m.suspendFailed(args) : m.reactivateFailed(args)}
      />
    {/if}
    {#if s.deactivated}
      <div class="k-callout k-callout--warn"><Icon name="warn" />{m.suspendedNotice()}</div>
    {/if}

    <section class="p-section" aria-labelledby="{id}-t" hidden={tab !== "tokens"}>
      <!-- Loaded on its own, like the trust rules: the page keeps its size budget. -->
      {#await import("#lib/tokens/Tokens.svelte")}
        <Loading lines={3} />
      {:then { default: Tokens }}
        {#key s.id}
          <Tokens
            source={serviceTokens(s.id)}
            texts={{
              scopeHelp: m.tokenScopeHelp(),
              allWorkspaces: m.tokenAllWorkspaces(),
              emptyTitle: m.tokensEmptyTitle(),
              emptyBody: m.tokensEmptyBody(),
              listLabel: m.tokensLabel({ name: s.name }),
              maxLine: m.tokensMaxLine,
            }}
          >
            {#snippet head({ open, ready })}
              <div class="t-head">
                <h2 id="{id}-t">{m.tokens()}</h2>
                <button class="k-btn k-btn--sm" disabled={!ready} onclick={open}>
                  <Icon name="plus" />{tk.newToken()}
                </button>
              </div>
            {/snippet}
          </Tokens>
        {/key}
      {:catch error}
        <ErrorState {error} />
      {/await}
    </section>

    <!-- Both tabs stay on the page: a secret or a rule's setup that was just made is still there on the way back. -->
    <div hidden={tab !== "trust-rules"}>
      <Lazy load={trustRules} loading={Loading}>
        {#snippet children(TrustRules)}
          {#key s.id}<TrustRules servicePrincipal={s} />{/key}
        {/snippet}
      </Lazy>
    </div>

    {#if tab === "access"}
      {#key s.id}
        <Lazy load={access}>
          {#snippet children(Access)}<Access id={s.id} name={s.name} />{/snippet}
        </Lazy>
      {/key}
    {/if}

    {#if opened > 0}
      <!-- Loaded when the form is first opened; it then stays, with what was typed. -->
      <Lazy load={forms}>
        {#snippet children(ui)}
          <ui.FormDialog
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
            <ui.Field label={m.renameLabel()} help={m.nameHelp()} error={nameError}>
              {#snippet control(at)}<input class="k-input" {...at} bind:value={newName} autocomplete="off" />{/snippet}
            </ui.Field>
          </ui.FormDialog>
        {/snippet}
      </Lazy>{/if}

    {#if asked}
      <!-- Loaded when one of them is first asked. -->
      <Lazy load={confirm}>
        {#snippet children(Confirm)}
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
          <Confirm
            bind:open={suspendOpen}
            title={m.suspendTitle({ name: s.name })}
            action={m.suspend()}
            danger
            busy={change.isPending}
            onconfirm={() => change.mutate({ one: s, suspend: true })}
          >
            <p>{m.suspendBody()}</p>
          </Confirm>
        {/snippet}
      </Lazy>{/if}
  {/if}
</div>
