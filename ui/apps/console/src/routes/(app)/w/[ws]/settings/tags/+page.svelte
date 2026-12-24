<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Governed tags, `/w/{ws}/settings/tags`: the tags this person may use, a form to make one, and for each its values
     and description, and Delete. A tag's key leads to the data it is on. One form is open at a time, above the list. The API does not say what a person may
     do with each tag, so the actions are always there and a refusal says who can. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import "#lib/tags/tags.css";
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/tags.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { isReserved, matching, notDeleted, ownerText, type Tag } from "#lib/tags/model.ts";
  import { deleteTag, tagsKey, tagsQuery } from "#lib/tags/queries.ts";
  import TagForm from "#lib/tags/TagForm.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const id = $props.id();
  $effect(() => getLive()?.watch(["tag.create", "tag.update", "tag.delete"]));

  const list = createInfiniteQuery(() => tagsQuery(ws));
  const tags = $derived((list.data?.pages ?? []).flatMap((p) => p.items).filter((t) => !isReserved(t.key)));
  let search = $state("");
  const shown = $derived(matching(tags, search));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));

  type Open = { form: "create" } | { form: "edit"; tag: Tag };
  let open = $state.raw<Open | undefined>();
  let said = $state("");
  let opener: HTMLElement | undefined;
  let newButton: HTMLButtonElement | undefined = $state();

  function show(e: MouseEvent, next: Open) {
    opener = e.currentTarget instanceof HTMLElement ? e.currentTarget : undefined;
    said = refused = "";
    open = next;
  }
  async function close() {
    open = undefined;
    await tick();
    (opener?.isConnected ? opener : newButton)?.focus();
  }
  const reread = () => client.invalidateQueries({ queryKey: tagsKey(ws) });
  // A save can finish after its form was replaced by another: that one keeps its draft.
  async function saved(text: string, which: Open) {
    said = text;
    await Promise.all([closing(which), reread()]);
  }
  const closing = (which: Open) => (open === which ? close() : undefined);

  let doomed = $state.raw<Tag | undefined>();
  let asking = $state(false);
  let refused = $state("");
  const remove = createMutation(() => ({
    mutationFn: (t: Tag) => deleteTag(ws, t.id),
    onSuccess: (_: void, t: Tag) => gone(t),
    onError: (error: unknown, t: Tag) => {
      // Someone else deleted it first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone(t);
      asking = false;
      refused = notDeleted(error, t.key);
      return reread();
    },
  }));
  async function gone(t: Tag) {
    asking = false;
    if (open && open.form !== "create" && open.tag.id === t.id) open = undefined;
    said = m.deleted({ key: t.key });
    await reread();
    newButton?.focus();
  }
  function ask(t: Tag) {
    said = refused = "";
    doomed = t;
    asking = true;
  }
</script>

<svelte:head><title>{m.title()} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
    <div class="actions">
      <a class="k-btn" href={resolve("/(app)/w/[ws]/settings", { ws })}>{m.backToSettings()}</a>
      <button
        class="k-btn k-btn--primary"
        type="button"
        bind:this={newButton}
        onclick={(e) => show(e, { form: "create" })}
      >
        <Icon name="plus" />
        {m.newTag()}
      </button>
    </div>
  </div>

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
      <TagForm
        {ws}
        tag={open.form === "edit" ? open.tag : undefined}
        onclose={() => closing(which)}
        onsaved={(text) => saved(text, which)}
      />
    {/if}
  {/key}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if list.isError && !list.isFetchNextPageError && tags.length === 0}
    <ErrorState error={list.error} read onRetry={() => list.refetch()} />
  {:else if tags.length === 0 && !list.hasNextPage}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="layers" />
  {:else}
    <div class="tg-search">
      <label class="sr-only" for="{id}-q">{m.search()}</label>
      <input
        id="{id}-q"
        class="k-input"
        type="search"
        placeholder={m.searchPlaceholder()}
        autocomplete="off"
        bind:value={search}
      />
    </div>
    {#if shown.length === 0}
      <Empty title={m.noMatchTitle()} body={m.noMatchBody()} icon="search" />
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.listLabel()}>
        <table class="k-grid k-grid--cards tg-table">
          <thead>
            <tr>
              <th>{m.colKey()}</th>
              <th>{m.colValues()}</th>
              <th>{m.colOwner()}</th>
              <th>{m.colChanged()}</th>
              <th>{m.colActions()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as t (t.id)}
              <tr>
                <td class="lead" data-label={m.colKey()}>
                  <a href={resolve("/(app)/w/[ws]/settings/tags/[tag]", { ws, tag: t.id })}>{t.key}</a>
                  {#if t.description}<span class="tg-about">{t.description}</span>{/if}
                </td>
                <td data-label={m.colValues()}>
                  {#if t.allowed_values.length === 0}{m.noValues()}{:else}
                    <ul class="tg-values">
                      {#each t.allowed_values as v (v)}<li class="k-chip">{v}</li>{/each}
                    </ul>
                  {/if}
                </td>
                <td data-label={m.colOwner()}>{ownerText(t)}</td>
                <td data-label={m.colChanged()}>{date.format(Date.parse(t.updated_at))}</td>
                <td data-label={m.colActions()}>
                  <div class="tg-acts">
                    {@render act(m.edit(), t, (e) => show(e, { form: "edit", tag: t }))}
                    {@render act(m.remove(), t, () => ask(t))}
                  </div>
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <More {list} label={m.more()} />
  {/if}
</div>

{#snippet act(text: string, t: Tag, onclick: (e: MouseEvent) => void)}
  <button class="k-btn k-btn--sm" type="button" aria-label={m.actionOn({ action: text, key: t.key })} {onclick}>
    {text}
  </button>
{/snippet}

<Confirm
  bind:open={asking}
  title={m.deleteTitle({ key: doomed?.key ?? "" })}
  action={m.remove()}
  danger
  busy={remove.isPending}
  typed={doomed?.key}
  typedLabel={m.deleteTyped({ key: doomed?.key ?? "" })}
  onconfirm={() => doomed && remove.mutate(doomed)}
>
  <p>{m.deleteBody()}</p>
</Confirm>
