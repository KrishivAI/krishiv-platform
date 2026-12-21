<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Secrets, `/w/{ws}/settings/secrets`: the secrets this person owns or may use, a form to make one, and for each a
     new value, its comment and Delete. No call answers a value, so the page has none to show. One form is open at a
     time, above the list. The API does not say what a person may do with each secret, so the actions are always
     there and a refusal says who can. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import "#lib/secrets/secrets.css";
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/secrets.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import CommentForm from "#lib/secrets/CommentForm.svelte";
  import { matching, notDeleted, type Secret, useText } from "#lib/secrets/model.ts";
  import { deleteSecret, secretsKey, secretsQuery } from "#lib/secrets/queries.ts";
  import SecretForm from "#lib/secrets/SecretForm.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const id = $props.id();
  $effect(() => getLive()?.watch(["secret.create", "secret.rotate", "secret.update"]));

  const list = createInfiniteQuery(() => secretsQuery(ws));
  const secrets = $derived((list.data?.pages ?? []).flatMap((p) => p.items));
  let search = $state("");
  const shown = $derived(matching(secrets, search));
  const date = $derived(new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" }));

  type Open = { form: "create" } | { form: "replace" | "comment"; secret: Secret };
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
  const reread = () => client.invalidateQueries({ queryKey: secretsKey(ws) });
  // A save can finish after its form was replaced by another: that one keeps its draft.
  async function saved(text: string, which: Open) {
    said = text;
    await Promise.all([closing(which), reread()]);
  }
  const closing = (which: Open) => (open === which ? close() : undefined);
  async function current(secretId: string): Promise<Secret | undefined> {
    // A failed read answers the data held from before: that is not the current version.
    const { data, error } = await list.refetch();
    if (error) throw error;
    return data?.pages.flatMap((p) => p.items).find((s) => s.id === secretId);
  }

  let doomed = $state.raw<Secret | undefined>();
  let asking = $state(false);
  let refused = $state("");
  const remove = createMutation(() => ({
    mutationFn: (s: Secret) => deleteSecret(ws, s),
    onSuccess: (_: void, s: Secret) => gone(s),
    onError: (error: unknown, s: Secret) => {
      // Someone else deleted it first: what was asked for is done.
      if (error instanceof ApiError && error.status === 404) return gone(s);
      asking = false;
      refused = notDeleted(error, s.name);
      return reread();
    },
  }));
  async function gone(s: Secret) {
    asking = false;
    if (open && open.form !== "create" && open.secret.id === s.id) open = undefined;
    said = m.deleted({ name: s.name });
    await reread();
    newButton?.focus();
  }
  function ask(s: Secret) {
    said = refused = "";
    doomed = s;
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
        {m.newSecret()}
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
    {#if open?.form === "comment"}
      {@const which = open}
      {@const secret = open.secret}
      <CommentForm
        {ws}
        {secret}
        current={() => current(secret.id)}
        onclose={() => closing(which)}
        onsaved={(text) => saved(text, which)}
      />
    {:else if open}
      {@const which = open}
      <SecretForm
        {ws}
        secret={open.form === "replace" ? open.secret : undefined}
        onclose={() => closing(which)}
        onsaved={(text) => saved(text, which)}
      />
    {/if}
  {/key}

  {#if list.isPending}
    <Loading lines={4} />
  {:else if list.isError && !list.isFetchNextPageError && secrets.length === 0}
    <ErrorState error={list.error} read onRetry={() => list.refetch()} />
  {:else if secrets.length === 0}
    <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="key" />
  {:else}
    <div class="se-search">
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
        <table class="k-grid k-grid--cards se-table">
          <thead>
            <tr>
              <th>{m.colName()}</th>
              <th>{m.colUse()}</th>
              <th>{m.colOwner()}</th>
              <th>{m.colReplaced()}</th>
              <th>{m.colActions()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as s (s.id)}
              <tr>
                <td class="lead" data-label={m.colName()}>
                  {s.full_name}
                  {#if s.comment}<span class="se-comment">{s.comment}</span>{/if}
                </td>
                <td data-label={m.colUse()}>{useText(s)}</td>
                <td data-label={m.colOwner()}>{s.owner}</td>
                <td data-label={m.colReplaced()}>
                  {s.rotated_at ? date.format(Date.parse(s.rotated_at)) : m.never()}
                </td>
                <td data-label={m.colActions()}>
                  <div class="se-acts">
                    {@render act(m.replaceValue(), s, (e) => show(e, { form: "replace", secret: s }))}
                    {@render act(m.editComment(), s, (e) => show(e, { form: "comment", secret: s }))}
                    {@render act(m.remove(), s, () => ask(s))}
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

{#snippet act(text: string, s: Secret, onclick: (e: MouseEvent) => void)}
  <button class="k-btn k-btn--sm" type="button" aria-label={m.actionOn({ action: text, name: s.full_name })} {onclick}>
    {text}
  </button>
{/snippet}

<Confirm
  bind:open={asking}
  title={m.deleteTitle({ name: doomed?.name ?? "" })}
  action={m.remove()}
  danger
  busy={remove.isPending}
  typed={doomed?.name}
  typedLabel={m.deleteTyped({ name: doomed?.name ?? "" })}
  onconfirm={() => doomed && remove.mutate(doomed)}
>
  <p>{m.deleteBody()}</p>
</Confirm>
