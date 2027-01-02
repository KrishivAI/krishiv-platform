<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- New secret, or (with `secret`) a new value for one. The value is here only while it is typed and sent: the
     mutation keeps nothing (`SECRET`), and the draft is emptied before the form closes: a closed dialog is in the page
     until its `close` event comes. The server's answer never holds it. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy } from "svelte";
  import { SECRET } from "#lib/api/secret.ts";
  import { catalogsQuery, schemasQuery } from "#lib/catalog/queries.ts";
  import * as m from "#lib/i18n/gen/secrets.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    choices,
    createBody,
    draftOf,
    type Field as FieldName,
    kindLabel,
    problems,
    refusal,
    rotateBody,
    useText,
    type Secret,
  } from "./model.ts";
  import { createSecret, replaceValue, secretsKey } from "./queries.ts";

  let {
    ws,
    secret,
    onclose,
    onsaved,
  }: { ws: string; secret?: Secret; onclose: () => void; onsaved: (said: string) => void } = $props();

  const client = useQueryClient();
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(secret));
  let show = $state(false);
  let wrong = $state<Partial<Record<FieldName, string>>>({});
  let refused = $state("");
  let open = $state(true);
  function setOpen(now: boolean) {
    if (!now) d.value = "";
    open = now;
  }
  onDestroy(() => (d.value = ""));

  const catalogs = createInfiniteQuery(() => ({ ...catalogsQuery(ws), enabled: !secret }));
  const schemas = createInfiniteQuery(() => ({
    ...schemasQuery(ws, d.catalog),
    enabled: !secret && d.catalog !== "",
  }));
  // A registered external database keeps no secrets of ours.
  const managed = $derived((catalogs.data?.pages ?? []).flatMap((p) => p.items).filter((c) => c.kind === "managed"));
  const inCatalog = $derived(d.catalog === "" ? [] : (schemas.data?.pages ?? []).flatMap((p) => p.items));

  const save = createMutation(() => ({
    ...SECRET,
    mutationFn: () => (secret ? replaceValue(ws, secret.id, rotateBody(d)) : createSecret(ws, createBody(d))),
    onSuccess: (saved: Secret) => {
      d.value = "";
      save.reset();
      onsaved(secret ? m.replaced({ name: saved.name }) : m.created({ name: saved.name }));
    },
    onError: (error: unknown) => {
      refused = refusal(error, secret ? "replace" : "create", secret?.name ?? d.name.trim()).text;
      save.reset();
      // It may have been saved all the same: the list below shows it.
      void client.invalidateQueries({ queryKey: secretsKey(ws) });
    },
  }));

  function submit() {
    refused = "";
    wrong = problems(d, !secret);
    if (Object.keys(wrong).length === 0) save.mutate();
  }
</script>

{#snippet value()}
  <Field label={secret ? m.newValueLabel() : m.valueLabel()} help={m.valueHelp()} error={wrong.value}>
    {#snippet control(at)}
      <textarea
        class="k-textarea"
        class:se-masked={!show}
        {...at}
        rows="3"
        bind:value={d.value}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"></textarea>
      <label class="k-check"><input type="checkbox" bind:checked={show} /> {m.valueShow()}</label>
    {/snippet}
  </Field>
{/snippet}

<FormDialog
  bind:open={() => open, setOpen}
  wide
  title={secret ? m.replaceTitle({ name: secret.name }) : m.newTitle()}
  action={secret ? (save.isPending ? m.replacing() : m.replace()) : save.isPending ? m.creating() : m.create()}
  busy={save.isPending}
  onsubmit={submit}
  {onclose}
  notice={refused ? notice : undefined}
>
  {#if secret}
    <p>{m.replaceIntro()}</p>
    {@render value()}
  {:else}
    <div class="k-form-row">
      <Field
        label={m.catalogLabel()}
        hint={catalogs.isSuccess && managed.length === 0 ? m.catalogNone() : undefined}
        error={wrong.catalog}
      >
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={d.catalog} onchange={() => (d.schema = "")}>
              <option value="">{m.catalogChoose()}</option>
              {#each managed as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
      <Field
        label={m.schemaLabel()}
        help={m.schemaHelp()}
        hint={d.catalog !== "" && schemas.isSuccess && inCatalog.length === 0 ? m.schemaNone() : undefined}
        error={wrong.schema}
      >
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={d.schema} disabled={d.catalog === ""}>
              <option value="">{m.schemaChoose()}</option>
              {#each inCatalog as s (s.id)}<option value={s.id}>{s.name}</option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    </div>
    {#if catalogs.isError && !catalogs.isFetchNextPageError}
      <ErrorState error={catalogs.error} onRetry={() => catalogs.refetch()} />
    {:else}
      <More list={catalogs} label={m.moreCatalogs()} />
    {/if}
    {#if d.catalog !== ""}
      {#if schemas.isError && !schemas.isFetchNextPageError}
        <ErrorState error={schemas.error} onRetry={() => schemas.refetch()} />
      {:else}
        <More list={schemas} label={m.moreSchemas()} />
      {/if}
    {/if}
    <Field label={m.nameLabel()} help={m.nameHelp()} error={wrong.name}>
      {#snippet control(at)}
        <input class="k-input" {...at} bind:value={d.name} autocomplete="off" autocapitalize="off" spellcheck="false" />
      {/snippet}
    </Field>
  {/if}

  <div class="k-form-row">
    <Field label={m.kindLabel()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={d.kind}>
            {#if secret && draftOf(secret).kind === ""}<option value="">{useText(secret)}</option>{/if}
            {#each choices(secret) as k (k)}<option value={k}>{kindLabel(k)}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
    {#if d.kind === "git_credential"}
      <Field label={m.hostLabel()} help={m.hostHelp()} hint={m.hostHint()} error={wrong.host}>
        {#snippet control(at)}
          <input
            class="k-input"
            {...at}
            bind:value={d.host}
            autocomplete="off"
            autocapitalize="off"
            spellcheck="false"
            inputmode="url"
          />
        {/snippet}
      </Field>
    {/if}
  </div>

  {#if !secret}
    {@render value()}
    <Field label={m.commentLabel()} help={m.commentHelp()} hint={m.commentHint()} error={wrong.comment}>
      {#snippet control(at)}<input class="k-input" {...at} bind:value={d.comment} autocomplete="off" />{/snippet}
    </Field>
  {/if}
</FormDialog>

{#snippet notice()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <p>{refused}</p>
  </div>
{/snippet}
