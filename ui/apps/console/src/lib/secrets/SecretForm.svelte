<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- New secret, or (with `secret`) a new value for one. The value is here only while it is typed and sent: the
     mutation keeps nothing (`SECRET`), and the draft is emptied when the form closes. The server's answer never
     holds it. -->
<script lang="ts">
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, onMount } from "svelte";
  import { SECRET } from "#lib/api/secret.ts";
  import { catalogsQuery, schemasQuery } from "#lib/catalog/queries.ts";
  import * as m from "#lib/i18n/gen/secrets.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import More from "#lib/states/More.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    createBody,
    draftOf,
    type Field,
    kindLabel,
    KINDS,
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
  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let d = $state(draftOf(secret));
  let show = $state(false);
  let wrong = $state<Partial<Record<Field, string>>>({});
  let refused = $state("");
  let form: HTMLFormElement | undefined = $state();
  onMount(() => form?.querySelector<HTMLElement>(secret ? "textarea" : "select")?.focus());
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

  function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    refused = "";
    wrong = problems(d, !secret);
    if (Object.keys(wrong).length > 0) {
      queueMicrotask(() => form?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus());
      return;
    }
    save.mutate();
  }
  const about = (field: Field, help = true) =>
    [help ? `${id}-${field}-h` : "", wrong[field] ? `${id}-${field}-e` : ""].filter(Boolean).join(" ") || undefined;
</script>

{#snippet problem(field: Field)}
  {#if wrong[field]}<p class="k-field-msg" id="{id}-{field}-e">{wrong[field]}</p>{/if}
{/snippet}

<form class="k-panel se-form" bind:this={form} onsubmit={submit} aria-labelledby="{id}-f" novalidate>
  <h2 id="{id}-f">{secret ? m.replaceTitle({ name: secret.name }) : m.newTitle()}</h2>
  {#if secret}<p>{m.replaceIntro()}</p>{/if}
  {#if refused}
    <div class="k-callout k-callout--warn" role="alert">
      <Icon name="warn" />
      <p>{refused}</p>
    </div>
  {/if}

  {#if !secret}
    <div class="k-field" class:k-field--error={wrong.catalog}>
      <label for="{id}-catalog">{m.catalogLabel()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-catalog"
          class="k-select"
          bind:value={d.catalog}
          onchange={() => (d.schema = "")}
          aria-invalid={wrong.catalog ? "true" : undefined}
          aria-describedby={about("catalog", catalogs.isSuccess && managed.length === 0)}
        >
          <option value="">{m.catalogChoose()}</option>
          {#each managed as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
      {#if catalogs.isSuccess && managed.length === 0}<p class="help" id="{id}-catalog-h">{m.catalogNone()}</p>{/if}
      {@render problem("catalog")}
      {#if catalogs.isError && !catalogs.isFetchNextPageError}
        <ErrorState error={catalogs.error} onRetry={() => catalogs.refetch()} />
      {:else}
        <More list={catalogs} label={m.moreCatalogs()} />
      {/if}
    </div>
    <div class="k-field" class:k-field--error={wrong.schema}>
      <label for="{id}-schema">{m.schemaLabel()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-schema"
          class="k-select"
          bind:value={d.schema}
          disabled={d.catalog === ""}
          aria-invalid={wrong.schema ? "true" : undefined}
          aria-describedby={about("schema")}
        >
          <option value="">{m.schemaChoose()}</option>
          {#each inCatalog as s (s.id)}<option value={s.id}>{s.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
      <p class="help" id="{id}-schema-h">
        {d.catalog !== "" && schemas.isSuccess && inCatalog.length === 0 ? m.schemaNone() : m.schemaHelp()}
      </p>
      {@render problem("schema")}
      {#if d.catalog !== ""}
        {#if schemas.isError && !schemas.isFetchNextPageError}
          <ErrorState error={schemas.error} onRetry={() => schemas.refetch()} />
        {:else}
          <More list={schemas} label={m.moreSchemas()} />
        {/if}
      {/if}
    </div>
    <div class="k-field" class:k-field--error={wrong.name}>
      <label for="{id}-name">{m.nameLabel()}</label>
      <input
        id="{id}-name"
        class="k-input"
        bind:value={d.name}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        aria-invalid={wrong.name ? "true" : undefined}
        aria-describedby={about("name")}
      />
      <p class="help" id="{id}-name-h">{m.nameHelp()}</p>
      {@render problem("name")}
    </div>
  {/if}

  <div class="k-field">
    <label for="{id}-kind">{m.kindLabel()}</label>
    <span class="k-select-wrap">
      <select id="{id}-kind" class="k-select" bind:value={d.kind}>
        {#if secret && draftOf(secret).kind === ""}<option value="">{useText(secret)}</option>{/if}
        {#each KINDS as k (k)}<option value={k}>{kindLabel(k)}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
  {#if d.kind === "git_credential"}
    <div class="k-field" class:k-field--error={wrong.host}>
      <label for="{id}-host">{m.hostLabel()}</label>
      <input
        id="{id}-host"
        class="k-input"
        bind:value={d.host}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        inputmode="url"
        aria-invalid={wrong.host ? "true" : undefined}
        aria-describedby={about("host")}
      />
      <p class="help" id="{id}-host-h">{m.hostHelp()}</p>
      {@render problem("host")}
    </div>
  {/if}

  <div class="k-field" class:k-field--error={wrong.value}>
    <label for="{id}-value">{secret ? m.newValueLabel() : m.valueLabel()}</label>
    <textarea
      id="{id}-value"
      class="k-textarea"
      class:se-masked={!show}
      rows="3"
      bind:value={d.value}
      autocomplete="off"
      autocapitalize="off"
      spellcheck="false"
      aria-invalid={wrong.value ? "true" : undefined}
      aria-describedby={about("value")}></textarea>
    <p class="help" id="{id}-value-h">{m.valueHelp()}</p>
    {@render problem("value")}
    <label class="k-check"><input type="checkbox" bind:checked={show} /> {m.valueShow()}</label>
  </div>

  {#if !secret}
    <div class="k-field" class:k-field--error={wrong.comment}>
      <label for="{id}-comment">{m.commentLabel()}</label>
      <input
        id="{id}-comment"
        class="k-input"
        bind:value={d.comment}
        autocomplete="off"
        aria-invalid={wrong.comment ? "true" : undefined}
        aria-describedby={about("comment")}
      />
      <p class="help" id="{id}-comment-h">{m.commentHelp()}</p>
      {@render problem("comment")}
    </div>
  {/if}

  <div class="se-acts">
    <button class="k-btn k-btn--primary" type="submit" disabled={save.isPending}>
      {secret ? (save.isPending ? m.replacing() : m.replace()) : save.isPending ? m.creating() : m.create()}
    </button>
    <button class="k-btn" type="button" onclick={onclose}>{m.cancel()}</button>
  </div>
</form>
