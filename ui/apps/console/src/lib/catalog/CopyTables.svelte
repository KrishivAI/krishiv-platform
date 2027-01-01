<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Copy tables", `?copy` on the page of a registered database's schema: the tables, where the copies go, how often
     and how. It makes a job with one ingest task and ends on the job's page; everything else is changed there. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { SvelteMap } from "svelte/reactivity";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/copytables.ts";
  import * as x from "#lib/i18n/gen/external.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atTime, expressionOf, pickOf, repeatAs, timeOf } from "#lib/jobs/cron.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { REPEAT_LABELS } from "#lib/jobs/schedule-text.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import More from "#lib/states/More.svelte";
  import Combo from "#lib/ui/Combo.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import CopyCursor from "./CopyCursor.svelte";
  import { COPY_REPEATS, copyable, copyJob, sameCopy, type CopyMode } from "./copytables.ts";
  import { foreignTablesQuery, noReader } from "./external.ts";
  import { kindWord, searchQuery } from "./namesearch.ts";
  import { nameParts } from "./objects.ts";

  let {
    ws,
    cat,
    parts,
  }: {
    ws: string;
    /** The catalog's id. */
    cat: string;
    /** The catalog's name and the schema's. */
    parts: string[];
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  const db = $derived(parts[0] ?? "");
  const sch = $derived(parts[1] ?? "");

  const list = createInfiniteQuery(() => ({ ...foreignTablesQuery(ws, cat, sch), retry: false }));
  const tables = $derived(list.data?.pages.flatMap((p) => p.items) ?? []);
  const cut = $derived(list.data?.pages.at(-1)?.truncated === true);
  const firstFree = $derived(tables.findIndex((t) => copyable(t.name)));
  const number = $derived(new Intl.NumberFormat(locale(), { notation: "compact", compactDisplay: "long" }));

  type Schema = { id: string; kind: string; name: string };
  let chosen = $state<string[]>([]);
  let into = $state<Schema>();
  let intoText = $state("");
  let pick = $state.raw(pickOf("0 2 * * *"));
  let mode = $state<CopyMode>("full");
  const cursors = new SvelteMap<string, string>();
  let named = $state<string>();
  const name = $derived(named ?? m.jobNameStart({ name: `${db}.${sch}` }));
  /** The problems show from the first try to send on, and each goes with its cause. */
  let tried = $state(false);

  /** The schemas that match. The catalog's search knows no schema of an outside database. */
  async function find(q: string) {
    const answer = await client.fetchQuery(searchQuery(ws, q));
    return {
      items: answer.items
        .filter((i) => i.kind === "schema" && !i.full_name.includes("`") && nameParts(i.full_name).length === 2)
        .map((i): Schema => ({ id: i.id, kind: i.kind, name: i.full_name })),
      more: answer.more,
    };
  }

  const create = createMutation(() => ({
    mutationFn: async (schema: Schema) =>
      body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws } },
          body: {
            name: name.trim(),
            definition: copyJob({
              catalog: db,
              schema: sch,
              tables: chosen,
              into: schema.name,
              mode,
              cursors,
              expression: expressionOf(pick),
            }),
          },
        }),
      ),
    onSuccess: async (job: { id: string }) => {
      await client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id }));
    },
  }));

  const same = $derived(sameCopy(chosen));
  const tablesWrong = $derived(
    chosen.length === 0 ? m.needTable() : same.length > 0 ? m.sameName({ names: same.join(", ") }) : undefined,
  );
  const nameWrong = $derived(name.trim() === "" || [...name.trim()].length > 128);
  const nameTaken = $derived(
    create.error instanceof ApiError && create.error.errorClass === "KRISHIV_JOB_NAME_TAKEN",
  );
  const cursorsMissing = $derived(mode === "append" && chosen.some((t) => !cursors.get(t)));

  let element = $state<HTMLFormElement>();
  async function focusFirst() {
    await tick();
    element?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  }
  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (create.isPending) return;
    tried = true;
    if (tablesWrong || !into || cursorsMissing || nameWrong) return focusFirst();
    try {
      await create.mutateAsync(into);
    } catch {
      // `create.error` is shown in the form.
      if (nameTaken) await focusFirst();
    }
  }
</script>

{#if !copyable(db) || !copyable(sch)}
  <Empty title={m.schemaDotted()} body={m.schemaDottedBody()} icon="db" />
{:else if list.isPending}
  <Loading />
{:else if list.isError && !list.isFetchNextPageError && noReader(list.error)}
  <Empty title={x.dbNoReader({ name: db })} body={x.dbNoReaderBody()} icon="db">
    {#snippet actions()}
      <button class="k-btn" type="button" onclick={() => list.refetch()}>{x.dbRetry()}</button>
    {/snippet}
  </Empty>
{:else if list.isError && !list.isFetchNextPageError}
  <ErrorState read error={list.error} onRetry={() => list.refetch()} />
{:else if tables.length === 0 && !list.hasNextPage}
  <Empty title={x.dbNothing()} body={x.dbNothingBody()} icon="db" />
{:else}
  <form class="stack k-measure" novalidate onsubmit={submit} bind:this={element} aria-label={m.title()}>
    <fieldset class="stack" disabled={create.isPending}>
      <fieldset aria-describedby={tried && tablesWrong ? `${uid}-tables-error` : undefined}>
        <legend>{m.tablesOf({ name: `${db}.${sch}` })}</legend>
        <ul>
          {#each tables as t, i (t.id)}
            {@const free = copyable(t.name)}
            <li>
              <label class="k-check">
                <input
                  type="checkbox"
                  value={t.name}
                  bind:group={chosen}
                  disabled={!free}
                  aria-invalid={tried && tablesWrong && i === firstFree ? "true" : undefined}
                />
                <span>
                  {t.name}
                  {#if !free}
                    <span class="line">{m.dotted()}</span>
                  {:else if t.estimated_rows != null}
                    <span class="line">
                      {m.rows({ count: t.estimated_rows, rows: number.format(t.estimated_rows) })}
                    </span>
                  {/if}
                </span>
              </label>
            </li>
          {/each}
        </ul>
        {#if tried && tablesWrong}<p class="k-field-msg" id="{uid}-tables-error">{tablesWrong}</p>{/if}
      </fieldset>
      <More {list} label={x.dbMore()} />
      {#if cut}<p class="muted">{x.dbTruncated()}</p>{/if}

      <Combo
        label={m.into()}
        help={m.intoHelp()}
        placeholder={m.intoPlaceholder()}
        error={tried && !into ? m.needInto() : undefined}
        bind:picked={into}
        bind:text={intoText}
        {find}
        word={(s) => kindWord(s.kind)}
      />
      <div class="k-form-row">
        <Field label={m.repeats()}>
          {#snippet control(at)}
            <span class="k-select-wrap">
              <select class="k-select" {...at} bind:value={() => pick.repeat, (r) => (pick = repeatAs(pick, r))}>
                {#each COPY_REPEATS as r (r)}<option value={r}>{REPEAT_LABELS[r]()}</option>{/each}
              </select>
              <Icon name="cd" small />
            </span>
          {/snippet}
        </Field>
        {#if pick.repeat !== "hourly"}
          <Field label={m.at()} short>
            {#snippet control(at)}
              <!-- An emptied input shows the kept time again once it is left. -->
              <input
                class="k-input"
                type="time"
                {...at}
                value={timeOf(pick)}
                oninput={(e) => (pick = atTime(pick, e.currentTarget.value))}
                onblur={(e) => (e.currentTarget.value = timeOf(pick))}
              />
            {/snippet}
          </Field>
        {/if}
      </div>
      <Radios
        label={m.each()}
        options={[
          { value: "full", label: m.full(), line: m.fullLine() },
          { value: "append", label: m.append(), line: m.appendLine() },
        ]}
        bind:value={mode}
      />
      {#if mode === "append"}
        {#each chosen as table (table)}
          <CopyCursor
            {ws}
            {cat}
            {sch}
            {table}
            value={cursors.get(table) ?? ""}
            error={tried && !cursors.get(table) ? m.needCursor() : undefined}
            onchange={(column) => cursors.set(table, column)}
          />
        {/each}
      {/if}
      <Field
        label={m.jobName()}
        help={m.jobNameHelp()}
        {...nameTaken ? { error: m.jobNameTaken() } : tried && nameWrong ? { error: m.needJobName() } : {}}
      >
        {#snippet control(at)}
          <input
            class="k-input"
            type="text"
            autocomplete="off"
            {...at}
            value={name}
            oninput={(e) => {
              named = e.currentTarget.value;
              if (nameTaken) create.reset();
            }}
          />
        {/snippet}
      </Field>
    </fieldset>
    {#if create.isError && !nameTaken}<ErrorState error={create.error} title={m.failed()} />{/if}
    <div class="row">
      <button class="k-btn k-btn--primary" disabled={create.isPending}>
        {create.isPending ? m.creating() : chosen.length === 0 ? m.title() : m.submit({ count: chosen.length })}
      </button>
    </div>
  </form>
{/if}

<style>
  fieldset {
    border: 0;
    margin: 0;
    padding: 0;
    min-width: 0;
  }
  legend {
    padding: 0;
    margin-block-end: var(--space-2);
    font-weight: 600;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li + li {
    border-block-start: 1px solid var(--border);
  }
  li .k-check {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-height: 44px;
    padding-block: var(--space-2);
    overflow-wrap: anywhere;
  }
  .line {
    display: block;
    color: var(--muted);
    font-size: 13px;
  }
</style>
