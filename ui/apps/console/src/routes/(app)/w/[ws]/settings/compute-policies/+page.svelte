<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Compute policies, `/w/{ws}/settings/compute-policies`, for the workspace's admins: what each team or person may
     make, a form to make or change a policy, Delete, and the computes that do not meet their owner's policy. One form
     is open at a time. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import "#lib/compute-policies/compute-policies.css";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { kindWord, membersQuery } from "#lib/access/model.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { breakWord, notDone, type Policy, rules } from "#lib/compute-policies/model.ts";
  import { complianceQuery, deletePolicy, policiesKey, policiesQuery } from "#lib/compute-policies/queries.ts";
  import { computeSizesQuery } from "#lib/computes/queries.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/compute-policies.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as st from "#lib/i18n/gen/states.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  $effect(() => getLive()?.watch(["compute_policy.create", "compute_policy.update", "compute_policy.delete"]));

  const caps = createQuery(() => capabilitiesQuery(ws));
  // A server that does not serve the report (404) names nothing: the page asks for itself.
  const allowed = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("settings") ?? false));
  const list = createInfiniteQuery(() => ({ ...policiesQuery(ws), enabled: allowed }));
  const policies = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  const sizes = createQuery(() => ({ ...computeSizesQuery(ws), enabled: allowed }));
  const order = $derived((sizes.data?.items ?? []).map((s) => s.name));
  const members = createQuery(() => ({ ...membersQuery(ws), enabled: allowed }));
  const breaks = createQuery(() => ({ ...complianceQuery(ws), enabled: allowed && policies.length > 0 }));

  const memberOf = (subject: string) => members.data?.find((x) => x.principal.id === subject);
  /** A policy may be for someone who is no member, or not any more: the page then has only the id. */
  const nameOf = (p: Policy) => memberOf(p.subject)?.name ?? p.subject;

  type Open = { form: "create" } | { form: "edit"; policy: Policy };
  let open = $state.raw<Open | undefined>();
  let said = $state("");
  let refused = $state("");
  let opener: HTMLElement | undefined;
  let newButton: HTMLButtonElement | undefined = $state();

  // From a menu, which has given the focus back to its button: that is where the focus returns.
  function show(next: Open) {
    opener = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    said = refused = "";
    open = next;
  }
  async function close() {
    open = undefined;
    await tick();
    (opener?.isConnected ? opener : newButton)?.focus();
  }
  const reread = () => client.invalidateQueries({ queryKey: policiesKey(ws) });
  // A save can finish after its form was replaced by another: that one keeps its draft.
  const closing = (which: Open) => (open === which ? close() : undefined);
  async function saved(text: string, which: Open) {
    said = text;
    await Promise.all([closing(which), reread()]);
  }
  async function current(id: string): Promise<Policy | undefined> {
    // A failed read answers the data held from before: that is not the current version.
    const { data, error } = await list.refetch();
    if (error) throw error;
    return data?.pages.flatMap((p) => p.items).find((p) => p.id === id);
  }

  let doomed = $state.raw<{ policy: Policy; name: string } | undefined>();
  let asking = $state(false);
  type Doomed = { policy: Policy; name: string };
  const remove = createMutation(() => ({
    mutationFn: ({ policy }: Doomed) => deletePolicy(ws, policy),
    onSuccess: (_: void, which: Doomed) => gone(which),
    onError: (error: unknown, which: Doomed) => {
      // Someone else deleted it first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone(which);
      asking = false;
      refused = notDone(error, which.name);
      return reread();
    },
  }));
  async function gone({ policy, name }: Doomed) {
    asking = false;
    if (open?.form === "edit" && open.policy.id === policy.id) open = undefined;
    said = m.deleted({ name });
    await reread();
    newButton?.focus();
  }
  function ask(policy: Policy) {
    said = refused = "";
    doomed = { policy, name: nameOf(policy) };
    asking = true;
  }

  // The form and the question are loaded when opened (U5's budget).
  const confirm = () => import("#lib/computes/Confirm.svelte");
  const policyForm = () => import("#lib/compute-policies/PolicyForm.svelte");
</script>

<svelte:head>
  <title>{caps.isSuccess && !allowed ? st.notFoundTitle() : m.title()} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  {#if caps.isPending}
    <Loading lines={5} />
  {:else if !allowed}
    <div class="k-page-head"><h1>{st.notFoundTitle()}</h1></div>
    <Empty title={st.notFoundTitle()} body={st.notFoundBody()} icon="sliders">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]", { ws })}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else}
    <PageHead
      title={m.title()}
      help={m.help()}
      back={{ href: resolve("/(app)/w/[ws]/settings", { ws }), label: m.backToSettings() }}
    >
      {#snippet actions()}
        <button
          class="k-btn k-btn--primary"
          type="button"
          bind:this={newButton}
          onclick={() => show({ form: "create" })}
        >
          <Icon name="plus" />
          {m.newPolicy()}
        </button>
      {/snippet}
    </PageHead>

    <div role="status">
      {#if said}<div class="k-callout k-callout--ok">
          <Icon name="check" />
          <p>{said}</p>
        </div>{/if}
    </div>
    {#if refused}
      <div class="k-callout k-callout--warn" role="alert">
        <Icon name="warn" />
        <p>{refused}</p>
      </div>
    {/if}

    {#key open}
      {#if open}
        {@const which = open}
        {@const policy = open.form === "edit" ? open.policy : undefined}
        {#if sizes.isPending}
          <Loading lines={4} />
        {:else if sizes.isError}
          <ErrorState error={sizes.error} read onRetry={() => sizes.refetch()} />
        {:else}
          <Lazy load={policyForm}>
            {#snippet children(PolicyForm)}
              <PolicyForm
                {ws}
                sizes={sizes.data.items}
                {policy}
                name={policy && nameOf(policy)}
                current={policy && (() => current(policy.id))}
                onclose={() => closing(which)}
                onsaved={(text) => saved(text, which)}
              />
            {/snippet}
          </Lazy>
        {/if}
      {/if}
    {/key}

    {#if list.isPending || members.isPending || sizes.isPending}
      <Loading lines={4} />
    {:else if list.isError && !list.isFetchNextPageError && policies.length === 0}
      <ErrorState error={list.error} read onRetry={() => list.refetch()} />
    {:else if policies.length === 0}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="sliders" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards cp-table cp-table--policies">
          <thead>
            <tr>
              <th>{m.colSubject()}</th>
              <th>{m.colAllows()}</th>
              <th>{m.colActions()}</th>
            </tr>
          </thead>
          <tbody>
            {#each policies as p (p.id)}
              {@const kind = memberOf(p.subject)?.principal.kind}
              <tr>
                <td class="lead" data-label={m.colSubject()}>
                  {nameOf(p)}{#if kind}<span class="cp-kind">{kindWord(kind)}</span>{/if}
                </td>
                <td data-label={m.colAllows()}>
                  <ul class="cp-rules">
                    {#each rules(p, order, locale()) as line (line)}<li>{line}</li>{/each}
                  </ul>
                </td>
                <td data-label={m.colActions()}>
                  <MoreMenu name={nameOf(p)}>
                    {#snippet items(close)}
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          show({ form: "edit", policy: p });
                        }}
                      >
                        {m.edit()}
                      </button>
                      <button
                        type="button"
                        role="menuitem"
                        class="danger"
                        onclick={() => {
                          close();
                          ask(p);
                        }}
                      >
                        {m.remove()}
                      </button>
                    {/snippet}
                  </MoreMenu>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <More {list} label={m.more()} />

      <section class="cp-breaks" aria-labelledby="cp-breaks">
        <h2 id="cp-breaks">{m.breaksTitle()}</h2>
        {#if breaks.isPending}
          <Loading lines={2} />
        {:else if breaks.isError}
          <ErrorState error={breaks.error} read onRetry={() => breaks.refetch()} />
        {:else if breaks.data.length === 0}
          <p class="muted">{m.breaksNone()}</p>
        {:else}
          <p class="muted">{m.breaksIntro()}</p>
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.breaksTitle()}>
            <table class="k-grid k-grid--cards cp-table">
              <thead>
                <tr>
                  <th>{m.breaksCompute()}</th>
                  <th>{m.breaksWhy()}</th>
                </tr>
              </thead>
              <tbody>
                {#each breaks.data as c (c.compute_id)}
                  <tr>
                    <td class="lead" data-label={m.breaksCompute()}>{c.name}</td>
                    <td data-label={m.breaksWhy()}>
                      <ul class="cp-rules">
                        {#each c.violations as word (word)}<li>{breakWord(word)}</li>{/each}
                      </ul>
                    </td>
                  </tr>
                {/each}
              </tbody>
            </table>
          </div>
        {/if}
      </section>
    {/if}
  {/if}
</div>

{#if doomed}
  {@const which = doomed}
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={asking}
        title={m.deleteTitle({ name: which.name })}
        action={m.remove()}
        danger
        busy={remove.isPending}
        onconfirm={() => remove.mutate(which)}
      >
        <p>{m.deleteBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>
{/if}
