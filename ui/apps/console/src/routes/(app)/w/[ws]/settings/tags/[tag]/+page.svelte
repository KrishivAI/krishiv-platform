<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One governed tag, `/w/{ws}/settings/tags/{tag}`: its values and owner, the data it is on, and a form to put it on
     more. The list leaves out data this person may not see. A listed name is only the last part of the full name, so
     it is no link. -->
<script lang="ts">
  import "#lib/tags/tags.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import * as m from "#lib/i18n/gen/tags-assign.ts";
  import * as tags from "#lib/i18n/gen/tags.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import type { Warning } from "#lib/tags/affected.ts";
  import { kindText, placeOf, removeRefusal, type TagAssignment, targetOf } from "#lib/tags/assign.ts";
  import { isReserved, ownerText } from "#lib/tags/model.ts";
  import Policies from "#lib/tags/Policies.svelte";
  import { assignmentsQuery, tagPageKeys, tagQuery } from "#lib/tags/queries.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.tag ?? "");
  const back = $derived({ href: resolve("/(app)/w/[ws]/settings/tags", { ws }), label: tags.title() });
  // The form is loaded when first opened, for the page's size budget.
  const assignForm = () => import("#lib/tags/AssignForm.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const tab = $derived(openTab(page.url, ["places", "access"]));
  const client = useQueryClient();
  $effect(() => getLive()?.watch(["tag.create", "tag.update", "tag.delete", "tag.assign", "tag.unassign"]));

  const one = createQuery(() => tagQuery(ws, id));
  const tag = $derived(one.data);
  const reserved = $derived(tag !== undefined && isReserved(tag.key));
  const missing = $derived(one.error instanceof ApiError && one.error.status === 404);
  const list = createInfiniteQuery(() => assignmentsQuery(ws, id));
  const places = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  const truncated = $derived(list.data?.pages.at(-1)?.truncated === true);
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));

  type Open = { at?: TagAssignment };
  let open = $state.raw<Open | undefined>();
  let said = $state("");
  let refused = $state("");
  let opener: HTMLElement | undefined;
  let assignButton: HTMLButtonElement | undefined = $state();
  /** Only a list read to its end says that a place is no longer in it. */
  const removed = $derived(
    open?.at !== undefined && !list.hasNextPage && !truncated && !places.some((a) => a.id === open?.at?.id),
  );

  // From a menu, which has given the focus back to its button: that is where the focus returns.
  function show(next: Open) {
    opener = document.activeElement instanceof HTMLElement ? document.activeElement : undefined;
    said = refused = "";
    open = next;
  }
  async function closing(which: Open) {
    if (open !== which) return;
    open = undefined;
    await tick();
    (opener?.isConnected ? opener : assignButton)?.focus();
  }
  const reread = () => Promise.all(tagPageKeys(ws, id).map((queryKey) => client.invalidateQueries({ queryKey })));
  // A save can finish after its form was replaced by another: that one keeps its draft.
  async function saved(text: string, which: Open) {
    said = text;
    await Promise.all([closing(which), reread()]);
  }

  let doomed = $state.raw<TagAssignment | undefined>();
  let asking = $state(false);
  const doomedPlace = $derived(doomed ? placeOf(doomed) : "");
  /** What taking it off would block: a value from a schema or a catalog can apply in its place. */
  let would = $state.raw<Warning | undefined>();
  const affected = () => import("#lib/tags/Affected.svelte");
  const remove = createMutation(() => ({
    mutationFn: async (a: TagAssignment) => (await import("#lib/tags/affected.ts")).takeOff(ws, id, a, !!would),
    onSuccess: (blocks: Warning | undefined, a: TagAssignment) => {
      if (!blocks) return gone(a);
      // The question may have been closed, or asked of another place, meanwhile.
      if (asking && doomed === a) would = blocks;
    },
    onError: (error: unknown, a: TagAssignment) => {
      // Someone else took it off first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone(a);
      asking = false;
      refused = removeRefusal(error, a.key, placeOf(a));
      return reread();
    },
  }));
  async function gone(a: TagAssignment) {
    asking = false;
    if (open?.at?.id === a.id) open = undefined;
    said = m.removed({ key: a.key, place: placeOf(a) });
    await reread();
    assignButton?.focus();
  }
  function ask(a: TagAssignment) {
    said = refused = "";
    would = undefined;
    doomed = a;
    asking = true;
  }
</script>

<svelte:head><title>{tag?.key ?? tags.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  {#if !tag}<PageHead title={tags.title()} {back} />{/if}
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search" />
  {:else if one.isError && !tag}
    <ErrorState error={one.error} read onRetry={() => one.refetch()} />
  {:else if !tag}
    <Loading lines={6} />
  {:else}
    <PageHead title={tag.key} {back} actions={reserved || tab === "access" ? undefined : actions} />
    <div class="tg-head">
      {#if tag.description}<p>{tag.description}</p>{/if}
      <p>{m.ownedBy({ who: ownerText(tag) })}</p>
      {#if reserved}<p>{m.reserved()}</p>{/if}
      {#if tag.allowed_values.length === 0}
        <p>{tags.noValues()}</p>
      {:else}
        <ul class="tg-values" aria-label={m.valuesTitle()}>
          {#each tag.allowed_values as v (v)}<li class="k-chip">{v}</li>{/each}
        </ul>
      {/if}
    </div>

    <Tabs
      tabs={[
        { id: "places", label: m.listTitle() },
        { id: "access", label: share.access() },
      ]}
      current={tab}
      label={share.tabsLabel()}
    />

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

    {#if tab === "access"}
      <Lazy load={accessTab} loading={Loading}>
        {#snippet children(AccessTab)}
          <AccessTab {ws} object="tag/{id}" name={tag.key} />
        {/snippet}
      </Lazy>
    {:else}
      {#key open}
        {#if open}
          {@const which = open}
          <Lazy load={assignForm}>
            {#snippet children(AssignForm)}
              <AssignForm
                {ws}
                {tag}
                at={which.at}
                {removed}
                onclose={() => closing(which)}
                onsaved={(text) => saved(text, which)}
              />
            {/snippet}
          </Lazy>
        {/if}
      {/key}

      <h2 class="tg-where">{m.listTitle()}</h2>
      {#if list.isPending}
        <Loading lines={4} />
      {:else if list.isError && !list.isFetchNextPageError && places.length === 0}
        <ErrorState error={list.error} read onRetry={() => list.refetch()} />
      {:else if places.length === 0 && !list.hasNextPage && !truncated}
        <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="layers" />
      {:else}
        {#if places.length > 0}{@render table(tag.allowed_values.length > 0)}{/if}
        <More {list} label={m.more()} />
        {#if truncated}<p class="k-callout">{m.truncated()}</p>{/if}
      {/if}

      {#key tag.id}<Policies {ws} {tag} />{/key}
    {/if}
  {/if}
</div>

{#snippet actions()}
  <button class="k-btn k-btn--primary" type="button" bind:this={assignButton} onclick={() => show({})}>
    <Icon name="plus" />
    {m.assign()}
  </button>
{/snippet}

{#snippet table(withValues: boolean)}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
    <table class="k-grid k-grid--cards tg-table">
      <thead>
        <tr>
          <th>{m.colObject()}</th>
          <th>{m.colColumn()}</th>
          <th>{m.colValue()}</th>
          <th>{m.colBy()}</th>
          <th>{m.colAt()}</th>
          {#if !reserved}<th>{m.colActions()}</th>{/if}
        </tr>
      </thead>
      <tbody>
        {#each places as a (a.id)}
          {@const on = targetOf(a)}
          <tr>
            <td class="lead" data-label={m.colObject()}>
              {on.name}
              <span class="tg-about">{kindText(on.kind)}</span>
            </td>
            <td data-label={m.colColumn()}>{a.column ?? m.whole()}</td>
            <td data-label={m.colValue()}>{a.value ?? m.none()}</td>
            <td data-label={m.colBy()}>{a.assigned_by.name ?? a.assigned_by.id}</td>
            <td data-label={m.colAt()}>{date.format(Date.parse(a.assigned_at))}</td>
            {#if !reserved}
              <td data-label={m.colActions()}>
                <MoreMenu name={placeOf(a)}>
                  {#snippet items(close)}
                    {#if withValues}
                      <button
                        type="button"
                        role="menuitem"
                        onclick={() => {
                          close();
                          show({ at: a });
                        }}
                      >
                        {m.change()}
                      </button>
                    {/if}
                    <button
                      type="button"
                      role="menuitem"
                      class="danger"
                      onclick={() => {
                        close();
                        ask(a);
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
  title={m.removeTitle({ key: doomed?.key ?? "", place: doomedPlace })}
  action={would?.goOn ?? m.remove()}
  danger
  busy={remove.isPending}
  onconfirm={() => doomed && remove.mutate(doomed)}
>
  <p>{m.removeBody()}</p>
  {#if would}
    {@const blocks = would.views}
    <Lazy load={affected}>
      {#snippet children(Affected)}<Affected would={blocks} />{/snippet}
    </Lazy>
  {/if}
</Confirm>
