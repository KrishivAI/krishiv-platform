<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The masks and row filters of one tag, on its page: the list, a form for a new one, and deleting one. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/tag-policies.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { isReserved, type Tag } from "./model.ts";
  import { deleteRefusal, kindText, nameOf, removeText, type TagPolicy } from "./policies.ts";
  import { deletePolicy, policiesKey, policiesQuery } from "./queries.ts";

  let { ws, tag }: { ws: string; tag: Tag } = $props();

  const id = $props.id();
  const client = useQueryClient();
  $effect(() => getLive()?.watch(["policy.create", "policy.delete"]));

  const reserved = $derived(isReserved(tag.key));
  const list = createInfiniteQuery(() => policiesQuery(ws, tag.id));
  const policies = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));
  const reread = () => client.invalidateQueries({ queryKey: policiesKey(ws, tag.id) });

  // The form is loaded when first opened, for the page's size budget.
  const form = () => import("./PolicyForm.svelte");
  let open = $state(false);
  let said = $state("");
  let refused = $state("");
  let newButton: HTMLButtonElement | undefined = $state();

  async function close() {
    open = false;
    await tick();
    newButton?.focus();
  }
  async function saved() {
    said = m.created();
    await Promise.all([close(), reread()]);
  }

  let doomed = $state.raw<TagPolicy | undefined>();
  let asking = $state(false);
  const remove = createMutation(() => ({
    mutationFn: (p: TagPolicy) => deletePolicy(ws, tag.id, p.id),
    onSuccess: () => gone(),
    onError: (error: unknown) => {
      // Someone else deleted it first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone();
      asking = false;
      refused = deleteRefusal(error, tag.key);
      return reread();
    },
  }));
  async function gone() {
    asking = false;
    said = m.removed();
    await reread();
    newButton?.focus();
  }
  function ask(p: TagPolicy) {
    said = refused = "";
    doomed = p;
    asking = true;
  }
</script>

<section class="tg-policies" aria-labelledby="{id}-h">
  <div class="tg-policies-head">
    <h2 id="{id}-h">{m.title()}</h2>
    {#if !reserved}
      <button
        class="k-btn"
        type="button"
        bind:this={newButton}
        onclick={() => {
          said = refused = "";
          open = true;
        }}
      >
        <Icon name="plus" />
        {m.newPolicy()}
      </button>
    {/if}
  </div>
  <p class="tg-policies-about muted">{m.about()}</p>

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
  {#if open}
    <Lazy load={form}>
      {#snippet children(PolicyForm)}
        <PolicyForm {ws} {tag} onclose={close} onsaved={saved} />
      {/snippet}
    </Lazy>
  {/if}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if list.isError && !list.isFetchNextPageError && policies.length === 0}
    <ErrorState error={list.error} read onRetry={() => list.refetch()} />
  {:else if policies.length === 0 && !list.hasNextPage}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="shield" />
  {:else}
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <p>{m.waiting()}</p>
    </div>
    {@render table(tag.allowed_values.length > 0 ? m.everyValue() : m.none())}
    <More {list} label={m.more()} />
  {/if}
</section>

{#snippet table(noValue: string)}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
    <table class="k-grid k-grid--cards tg-table">
      <thead>
        <tr>
          <th>{m.colPolicy()}</th>
          <th>{m.colValue()}</th>
          <th>{m.colExcept()}</th>
          <th>{m.colBy()}</th>
          <th>{m.colAt()}</th>
          {#if !reserved}<th>{m.colActions()}</th>{/if}
        </tr>
      </thead>
      <tbody>
        {#each policies as p (p.id)}
          <tr>
            <td class="lead" data-label={m.colPolicy()}>
              {kindText(p.kind)}
              <code class="tg-sql mono">{p.expression}</code>
            </td>
            <td data-label={m.colValue()}>{p.value ?? noValue}</td>
            <td data-label={m.colExcept()}>
              {p.except_teams.map((t) => t.name ?? t.id).join(", ") || m.none()}
            </td>
            <td data-label={m.colBy()}>{p.created_by.name ?? p.created_by.id}</td>
            <td data-label={m.colAt()}>{date.format(Date.parse(p.created_at))}</td>
            {#if !reserved}
              <td data-label={m.colActions()}>
                <MoreMenu name={nameOf(p)}>
                  {#snippet items(close)}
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
            {/if}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
{/snippet}

<Confirm
  bind:open={asking}
  title={m.removeTitle()}
  action={m.remove()}
  danger
  busy={remove.isPending}
  onconfirm={() => doomed && remove.mutate(doomed)}
>
  {#if doomed}
    <p>{removeText(doomed.kind, tag.key)}</p>
    <code class="tg-sql mono">{doomed.expression}</code>
  {/if}
</Confirm>
