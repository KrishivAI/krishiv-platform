<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new alert in its few usual fields: a saved query, a limit for the number in one of its columns, and how often to
     look. The rest (values for the query, other conditions, a wait) is on the page behind "More settings". -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { AlertObject } from "#lib/alerts/document.ts";
  import { check, documentOf, emptyAlert, serverProblems, type Problem } from "#lib/alerts/form.ts";
  import NotNotified from "#lib/alerts/NotNotified.svelte";
  import { alertKey, alertsKey, createAlert } from "#lib/alerts/queries.ts";
  import { readQuery } from "#lib/alerts/query.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { nameOf } from "#lib/dashboards/edit.ts";
  import { savedQueriesQuery } from "#lib/dashboards/edit-queries.ts";
  import { savedQueryQuery } from "#lib/dashboards/saved.ts";
  import * as m from "#lib/i18n/gen/activity-alert.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";

  let { ws, onclose, onmade }: { ws: string; onclose: () => void; onmade: (id: string) => void } = $props();

  /** Other alerts may have the name already: the next free one of so many is taken. */
  const NAMES = 9;
  const client = useQueryClient();
  const values = $state(emptyAlert());
  let open = $state(true);
  let tried = $state(false);

  const queries = createQuery(() => savedQueriesQuery(ws));
  const chosen = createQuery(() => ({ ...savedQueryQuery(ws, values.query), enabled: values.query !== "" }));
  const text = $derived(chosen.data && readQuery(chosen.data.document));
  const declared = $derived(text?.parameters ?? []);
  const title = $derived(text?.title || values.query);

  const taken = (e: unknown) => e instanceof ApiError && e.errorClass === "KRISHIV_OBJECT_NAME_TAKEN";
  const create = createMutation(() => ({
    mutationFn: async (o: { name: string; doc: ReturnType<typeof documentOf>; version: number }) => {
      for (let n = 1; ; n += 1) {
        try {
          return await createAlert(ws, n === 1 ? o.name : `${o.name.slice(0, 60)}_${String(n)}`, o.doc, o.version);
        } catch (e) {
          if (!taken(e) || n === NAMES) throw e;
        }
      }
    },
    onSuccess: (made: AlertObject) => {
      client.setQueryData(alertKey(ws, made.id), made);
      void client.invalidateQueries({ queryKey: [...alertsKey(ws), "list"] });
      onmade(made.id);
    },
    onError: (e: unknown) => {
      if (e instanceof ApiError && e.errorClass === "KRISHIV_ALERT_QUERY_MOVED") void chosen.refetch();
    },
  }));

  const whole = $derived({ ...values, title, name: nameOf(title) || "alert" });
  const problems = $derived<Problem[]>(tried ? check(whole, declared, true) : []);
  const needsValues = $derived(problems.some((p) => p.startsWith("parameter:")));
  const refusal = $derived(create.error instanceof ApiError ? create.error : undefined);
  const refused = $derived(refusal?.status === 400 ? serverProblems(refusal.body?.details) : []);
  const wrong = (p: Problem, words: string) => (problems.includes(p) ? { error: words } : {});

  function submit() {
    tried = true;
    if (!chosen.data || check(whole, declared, true).length > 0) return;
    create.mutate({ name: whole.name, doc: documentOf(whole, declared), version: chosen.data.version });
  }
</script>

{#snippet notice()}
  {#if needsValues}<p class="k-field-msg" role="alert">{m.needsValues()}</p>{/if}
  {#if chosen.isError && values.query !== ""}
    <ErrorState error={chosen.error} onRetry={() => void chosen.refetch()} />
  {:else if refusal?.errorClass === "KRISHIV_ALERT_QUERY_MOVED"}
    <p class="k-field-msg" role="alert">{m.moved()}</p>
  {:else if create.isError}
    <ErrorState error={create.error} title={m.failed()} detail={refused.join(" ") || undefined} />
  {/if}
{/snippet}

<FormDialog
  bind:open
  title={m.title()}
  action={m.create()}
  busy={create.isPending || (values.query !== "" && chosen.isPending && !chosen.isError)}
  locked={create.isPending}
  onsubmit={submit}
  {onclose}
  {notice}
>
  {#if queries.isError && !queries.data}
    <ErrorState read error={queries.error} onRetry={() => void queries.refetch()} />
  {:else}
    <Field
      label={m.query()}
      help={m.queryHelp()}
      {...queries.data?.length === 0 ? { hint: m.noQueries() } : {}}
      {...wrong("query", m.queryMissing())}
    >
      {#snippet control(at)}
        <select class="k-select" {...at} disabled={!queries.data} bind:value={values.query}>
          <option value="">{m.pick()}</option>
          {#each queries.data ?? [] as q (q.name)}<option value={q.name}>{q.title}</option>{/each}
        </select>
      {/snippet}
    </Field>
    <Field label={m.column()} help={m.columnHelp()} {...wrong("column", m.columnMissing())}>
      {#snippet control(at)}
        <input class="k-input" {...at} autocomplete="off" spellcheck="false" bind:value={values.column} />
      {/snippet}
    </Field>
    <div class="k-form-row">
      <Field label={m.when()}>
        {#snippet control(at)}
          <select class="k-select" {...at} bind:value={values.operator}>
            <option value="gt">{m.above()}</option>
            <option value="lt">{m.below()}</option>
            <option value="eq">{m.equal()}</option>
          </select>
        {/snippet}
      </Field>
      <Field label={m.number()} {...wrong("threshold", m.numberMissing())}>
        {#snippet control(at)}
          <input class="k-input" {...at} inputmode="decimal" autocomplete="off" bind:value={values.threshold} />
        {/snippet}
      </Field>
    </div>
    <Field label={m.check()}>
      {#snippet control(at)}
        <select class="k-select" {...at} bind:value={values.every}>
          <option value="5">{m.every5()}</option>
          <option value="15">{m.every15()}</option>
          <option value="60">{m.hour()}</option>
          <option value="1440">{m.day()}</option>
        </select>
      {/snippet}
    </Field>
    <NotNotified />
    <p><a href={resolve("/(app)/w/[ws]/alerts/new", { ws })}>{m.more()}</a></p>
  {/if}
</FormDialog>
