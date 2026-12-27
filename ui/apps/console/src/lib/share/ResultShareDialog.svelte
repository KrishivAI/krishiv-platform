<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Share results: copies the rows of one finished statement, as the caller sees them, for named people. The form says what
     they will see before anything is copied. After that the state comes only from reading the share: a repeated create answers
     what the first one did, `copying`, whatever has happened since. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { endText, fromLocal, toLocal, zoneName } from "#lib/access/ends.ts";
  import { numberText } from "#lib/alerts/text.ts";
  import { api, body } from "#lib/api/client.ts";
  import type { components } from "#lib/api/schema.gen.ts";
  import * as m from "#lib/i18n/gen/resultshare.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { ResultColumn, Statement } from "#lib/sql/model.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { shareKeys } from "./keys.ts";
  import ResultPeople from "./ResultPeople.svelte";
  import {
    DEFAULT_LIFE,
    endAllowed,
    MOST_PEOPLE,
    MOST_ROWS,
    reasonText,
    resultQuery,
    sharingQuery,
    titleTooLong,
  } from "./results.ts";

  let {
    ws,
    statement,
    columns,
    onclose,
  }: { ws: string; statement: Statement; columns: ResultColumn[]; onclose: () => void } = $props();
  const id = $props.id();
  const client = useQueryClient();
  const zone = zoneName();

  let dialog: HTMLDialogElement | undefined = $state();
  let titleField: HTMLInputElement | undefined = $state();
  let peopleField: HTMLInputElement | undefined = $state();
  let endField: HTMLInputElement | undefined = $state();
  let linkField: HTMLInputElement | undefined = $state();

  let title = $state("");
  let picked = $state.raw<components["schemas"]["PrincipalChoice"][]>([]);
  let end = $state(toLocal(Date.now() + DEFAULT_LIFE, zone));
  let errors = $state.raw({ title: "", people: "", end: "" });
  let share = $state("");
  let copied = $state("");

  $effect(() => {
    if (dialog && !dialog.open) dialog.showModal();
  });

  const allowed = createQuery(() => sharingQuery(ws));
  const one = createQuery(() => resultQuery(ws, share));
  const at = $derived(fromLocal(end, zone));
  const link = $derived(share ? location.origin + resolve("/(app)/w/[ws]/files/results/[share]", { ws, share }) : "");
  const count = (n: number) => numberText(n, locale());
  const size = $derived(
    statement.row_count === undefined || statement.row_count === null
      ? m.sizeUnknown({ most: count(MOST_ROWS), columns: count(columns.length) })
      : m.sizeKnown({ rows: count(statement.row_count), columns: count(columns.length) }),
  );

  // The same form sent twice, after an answer that was lost, is one share; a changed form or a failed copy is a new one.
  let sent = { form: "", key: "" };
  const create = createMutation(() => ({
    mutationFn: async (form: components["schemas"]["CreateResultShare"]) => {
      const text = JSON.stringify(form);
      if (sent.form !== text) sent = { form: text, key: crypto.randomUUID() };
      return body(
        await api.POST("/api/v1/w/{ws}/result-shares", {
          params: { path: { ws }, header: { "Idempotency-Key": sent.key } },
          body: form,
        }),
      );
    },
    onSuccess: (made) => {
      share = made.id;
      void client.invalidateQueries({ queryKey: shareKeys.resultList(ws, "by_me") });
    },
  }));

  function submit(event: SubmitEvent): void {
    event.preventDefault();
    const name = title.trim();
    errors = {
      title: name === "" ? m.nameRequired() : titleTooLong(name) ? m.nameLong() : "",
      people:
        picked.length === 0
          ? m.peopleRequired()
          : picked.length > MOST_PEOPLE
            ? m.peopleMany({ most: count(MOST_PEOPLE) })
            : "",
      end: endAllowed(at, Date.now()) ? "" : m.endBad(),
    };
    if (errors.title) titleField?.focus();
    else if (errors.people) peopleField?.focus();
    else if (errors.end) endField?.focus();
    else if (at !== undefined && !create.isPending)
      create.mutate({
        statement_id: statement.id,
        title: name,
        people: picked.map((p) => p.id),
        ends_at: new Date(at).toISOString(),
      });
  }

  function again(): void {
    sent = { form: "", key: "" };
    share = "";
    create.reset();
  }

  async function copy(): Promise<void> {
    try {
      await navigator.clipboard.writeText(link);
      copied = m.copied();
    } catch {
      copied = m.copyFailed();
      linkField?.select();
    }
  }
</script>

<dialog
  bind:this={dialog}
  class="k-dialog result-dialog"
  aria-labelledby="{id}-h"
  onclose={() => {
    if (!dialog?.open) onclose();
  }}
>
  <header><h2 id="{id}-h">{m.title()}</h2></header>
  {#if allowed.isPending}
    <Loading lines={4} />
    <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.cancel()}</button></footer>
  {:else if allowed.isError}
    <ErrorState read error={allowed.error} onRetry={() => allowed.refetch()} />
    <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.close()}</button></footer>
  {:else if !allowed.data && !share}
    <div class="k-callout k-callout--plain" role="status">
      <Icon name="info" />
      <p><strong>{m.offTitle()}</strong><br />{m.offBody()}</p>
    </div>
    <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.close()}</button></footer>
  {:else if share}
    <div class="stack" aria-live="polite">
      {#if one.isError}
        <ErrorState read error={one.error} onRetry={() => one.refetch()} />
      {:else if one.data?.state === "ready"}
        <p>{m.ready()}</p>
        <div class="k-field">
          <label for="{id}-l">{m.link()}</label>
          <div class="row link">
            <input id="{id}-l" class="k-input" readonly value={link} bind:this={linkField} />
            <button type="button" class="k-btn" onclick={copy}>{m.copyLink()}</button>
          </div>
          <p class="help">{copied}</p>
        </div>
      {:else if one.data && one.data.state !== "copying"}
        <div class="k-callout k-callout--err">
          <Icon name="warn" />
          <p><strong>{m.failed()}</strong> {reasonText(one.data)}</p>
        </div>
      {:else}
        <p>{m.copying()}</p>
        <Loading lines={1} />
      {/if}
    </div>
    <footer>
      {#if one.data?.state === "failed"}
        <button type="button" class="k-btn" onclick={again}>{m.again()}</button>
      {/if}
      <button type="button" class="k-btn k-btn--primary" onclick={() => dialog?.close()}>{m.close()}</button>
    </footer>
  {:else}
    <form class="stack" novalidate onsubmit={submit}>
      <div class="stack notice">
        <p><strong>{m.warnWho()}</strong></p>
        <p>{size}</p>
        <!-- A wide result's names scroll inside the dialog: the keyboard scrolls them too. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <ul class="columns" tabindex="0" aria-label={m.columnNames()}>
          {#each columns as c, i (i)}<li><code>{c.name}</code></li>{/each}
        </ul>
        <p>{m.warnCopy()}</p>
        {#if at !== undefined}<p>{m.warnEnd({ when: endText(new Date(at).toISOString()) })}</p>{/if}
      </div>
      <div class="k-field" class:k-field--error={errors.title}>
        <label for="{id}-t">{m.nameLabel()}</label>
        <input
          id="{id}-t"
          class="k-input"
          autocomplete="off"
          bind:this={titleField}
          bind:value={title}
          aria-invalid={errors.title ? "true" : undefined}
          aria-describedby="{id}-th{errors.title ? ` ${id}-te` : ''}"
        />
        <p class="help" id="{id}-th">{m.nameHint()}</p>
        {#if errors.title}<p class="k-field-msg" id="{id}-te">{errors.title}</p>{/if}
      </div>
      <ResultPeople {ws} bind:picked bind:field={peopleField} error={errors.people} />
      <div class="k-field" class:k-field--error={errors.end}>
        <label for="{id}-u">{m.endLabel()}</label>
        <input
          id="{id}-u"
          type="datetime-local"
          class="k-input"
          bind:this={endField}
          bind:value={end}
          aria-invalid={errors.end ? "true" : undefined}
          aria-describedby="{id}-uh{errors.end ? ` ${id}-ue` : ''}"
        />
        <p class="help" id="{id}-uh">{m.endHelp({ zone })}</p>
        {#if errors.end}<p class="k-field-msg" id="{id}-ue">{errors.end}</p>{/if}
      </div>
      {#if create.isError}
        <ErrorState error={create.error} title={m.failed()} />
      {/if}
      <footer>
        <button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.cancel()}</button>
        <button type="submit" class="k-btn k-btn--primary" disabled={create.isPending}>{m.submit()}</button>
      </footer>
    </form>
  {/if}
</dialog>

<style>
  .result-dialog {
    width: min(640px, 100%);
  }
  .notice p {
    margin: 0;
  }
  .columns {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1) var(--space-3);
    margin: 0;
    padding: 0;
    max-height: 7rem;
    overflow: auto;
    list-style: none;
    overflow-wrap: anywhere;
  }
  .link .k-input {
    flex: 1;
    min-width: 0;
  }
</style>
