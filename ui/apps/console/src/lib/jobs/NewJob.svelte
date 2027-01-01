<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New" on the Jobs page, `?new=job`: what should run. A query is asked for in a second window (`?new=query`) and
     saved with `POST …/jobs` as a job of one step; several steps and a pipeline have pages of their own. -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { beforeNavigate, goto, type BeforeNavigate } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { savedQueriesQuery } from "#lib/dashboards/edit-queries.ts";
  import { savedQueryQuery, sqlOf } from "#lib/dashboards/saved.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import * as m from "#lib/i18n/gen/jobs-new.ts";
  import { newJobCompute } from "#lib/computes/only.ts";
  import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
  import { savingTo } from "#lib/computes/saving.ts";
  import { samePerson } from "#lib/person.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import { NoSuchTable, RowsTo as Rows, tableIsThere } from "#lib/sql/rows-to.svelte.ts";
  import RowsTo from "#lib/sql/RowsTo.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { followOwnZone } from "#lib/jobs/own-zone.svelte.ts";
  import { ownZone, zoneChoices } from "#lib/zones.ts";
  import Choice from "./Choice.svelte";
  import ComputeSelect from "./ComputeSelect.svelte";
  import { triesFrom, triesOf, triesOptions } from "./fails.ts";
  import { check, definitionOf, emptyJobForm, emptyTrigger, serverProblems, unclaimed, type Problems } from "./form.ts";
  import { jobKeys } from "./keys.ts";
  import Leave from "./Leave.svelte";
  import ScheduleFields from "./ScheduleFields.svelte";

  let {
    ws,
    view,
    pipelines,
    onview,
  }: {
    ws: string;
    view: "job" | "query";
    /** The person may make a pipeline. */
    pipelines: boolean;
    /** Another window, or none. */
    onview: (view: "job" | "query" | undefined) => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const STEP = "/definition/tasks/0";
  const zones = $derived(zoneChoices(Intl.supportedValuesOf("timeZone"), [ownZone()]));
  const empty = () => ({ ...emptyJobForm(), triggers: [emptyTrigger(ownZone())] });
  let values = $state(empty());
  followOwnZone(() => values.triggers);
  const task = $derived(values.tasks[0]);
  const trigger = $derived(values.triggers[0]);

  // A saved query's text is shown as it is saved, and the job gets a copy of it; what was typed waits behind it.
  const queries = createQuery(() => ({ ...savedQueriesQuery(ws), enabled: view === "query" }));
  let chosen = $state("");
  const saved = createQuery(() => ({ ...savedQueryQuery(ws, chosen), staleTime: 0, enabled: chosen !== "" }));
  const sql = $derived(chosen === "" ? (task?.statements[0] ?? "") : saved.data ? sqlOf(saved.data) : "");
  const asksFor = $derived.by(() => {
    const { parameters } = (saved.data?.document ?? {}) as { parameters?: unknown };
    if (chosen === "" || !Array.isArray(parameters)) return [];
    return parameters.flatMap((p: { name?: unknown }) => (typeof p?.name === "string" ? [p.name] : []));
  });
  const to = new Rows(() => sql);
  /** The name it was given by the choice of a query: the next choice may change it, a typed one stays. */
  let given = "";
  function choose(name: string) {
    chosen = name;
    if (values.name !== given) return;
    given = name;
    values.name = name;
  }

  // What is typed stays between the two windows. Closing them, or going elsewhere, asks first; also while it is saved,
  // which can fail. The browser closes a window at Escape by itself: it opens again for someone who stays.
  const typed = $derived(JSON.stringify(values) !== JSON.stringify(empty()) || chosen !== "" || to.table !== "");
  let shown = $state(true);
  let asking = $state(false);
  let leaving = $state.raw<BeforeNavigate>();
  let passing = false;
  $effect(() => {
    if (!asking && !passing) shown = true;
  });
  function close() {
    if (!typed) return onview(undefined);
    leaving = undefined;
    asking = true;
  }
  beforeNavigate((move) => {
    const to = move.to?.url;
    const windows = to?.pathname === page.url.pathname && to.searchParams.has("new");
    if (passing || !typed || windows || leavesSession(move.to)) return;
    move.cancel();
    if (move.willUnload || !to) return;
    leaving = move;
    asking = true;
  });

  // Back and Escape work while the job is saved. Its page then opens only for someone who still waits for it here.
  let left = false;
  let idIn = $state.raw(savingTo());
  // The draft is this person's: another tab of the browser may sign somebody else in.
  let same = samePerson();
  let pinned = $state<string>();
  // The save asks again when this fails.
  $effect(() => {
    const of = idIn;
    pinned = undefined;
    void of(ws)
      .then((id) => of === idIn && (pinned = id))
      .catch(() => undefined);
  });
  onDestroy(() => (left = true));
  let looked = $state<string>();
  const create = createMutation(() => ({
    // `into` is the workspace of the click: another one may be open once the table and the computes are read.
    mutationFn: async (into: string) => {
      const now = $state.snapshot(values);
      const { statements, table } = to.sent();
      const sent = { ...now, tasks: now.tasks.map((t) => ({ ...t, statements })) };
      looked = table;
      const id = await idIn(into);
      await tableIsThere(client, id, table);
      if (sent.compute === "") sent.compute = newJobCompute(await usableComputesNow(client, into, id));
      await same();
      const job = body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws: id } },
          body: { name: sent.name.trim(), definition: definitionOf(sent) },
        }),
      );
      return { job, at: await addressOf(into, id) };
    },
    onSuccess: async ({ job, at }, into) => {
      await client.invalidateQueries({ queryKey: jobKeys.jobs(into) });
      if (left) return;
      if (view !== "query" || into !== page.params.ws) {
        // Saved: the window starts empty the next time, so that the same job is not made twice.
        values = empty();
        chosen = given = to.table = "";
        to.rows = "replace";
        tried = false;
        idIn = savingTo();
        same = samePerson();
        return;
      }
      passing = true;
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws: at, job: job.id }));
    },
  }));

  let tried = $state(false);
  const server = $derived<Problems>(
    create.error instanceof ApiError && create.error.status === 400 ? serverProblems(create.error.body?.details) : {},
  );
  /** The form with the text shown, which `check` looks at. */
  const shownValues = () => ({ ...values, tasks: values.tasks.map((t) => ({ ...t, statements: [sql] })) });
  const problems = $derived<Problems>({ ...(tried ? check(shownValues()) : {}), ...server });
  const under = (pointer: string) =>
    Object.entries(problems).find(([k]) => k === pointer || k.startsWith(`${pointer}/`))?.[1];
  const unusable = $derived.by(() => {
    if (chosen === "") return sql.trim() ? "" : m.problemQuery();
    if (saved.isError) return m.problemUnread();
    if (!saved.data) return m.problemReading();
    if (asksFor.length > 0) return m.problemValues({ names: asksFor.join(", ") });
    return sql.trim() ? "" : m.problemEmpty();
  });
  const query = $derived((tried && unusable) || under(`${STEP}/statements`));
  const missing = $derived(create.error instanceof NoSuchTable ? looked : undefined);
  const general = $derived(create.isError && missing === undefined && Object.keys(server).length === 0);
  const unplaced = $derived(unclaimed(problems, values));

  function send() {
    tried = true;
    if (!unusable && to.complete && Object.keys(check(shownValues())).length === 0) create.mutate(ws);
  }
</script>

{#if view === "job"}
  <FormDialog bind:open={shown} title={m.title()} onclose={close}>
    <p class="sub">{m.ask()}</p>
    <ul class="k-list">
      <ListRow icon="code" name={m.query()} line={m.queryLine()} onselect={() => onview("query")} />
      <ListRow icon="jobs" name={m.steps()} line={m.stepsLine()} href={resolve("/(app)/w/[ws]/jobs/new", { ws })} />
      {#if pipelines}
        <ListRow
          icon="pipe"
          name={m.pipeline()}
          line={m.pipelineLine()}
          href={`${resolve("/(app)/w/[ws]/pipelines", { ws })}?new=pipeline`}
        />
      {/if}
    </ul>
  </FormDialog>
{:else}
  <FormDialog
    bind:open={shown}
    title={m.title()}
    action={create.isPending ? m.creating() : m.create()}
    busy={create.isPending}
    onsubmit={send}
    onback={() => onview("job")}
    onclose={close}
  >
    {#if task && trigger}
      <fieldset class="jb-window stack" disabled={create.isPending}>
        <div class="jb-grid">
          {#if chosen !== "" || queries.data?.length}
            <div class="k-field">
              <label for="{id}-s">{m.startFrom()}</label>
              <select id="{id}-s" class="k-select" bind:value={() => chosen, choose}>
                <option value="">{m.ownText()}</option>
                {#each queries.data ?? [] as q (q.name)}<option value={q.name}>{q.title || q.name}</option>{/each}
              </select>
            </div>
          {/if}
          <div class="k-field" class:k-field--error={problems["/name"]}>
            <label for="{id}-n">{em.colName()}</label>
            <input
              id="{id}-n"
              class="k-input"
              bind:value={values.name}
              placeholder={em.formNameExample()}
              autocomplete="off"
              spellcheck="false"
              maxlength="128"
              aria-invalid={problems["/name"] ? "true" : undefined}
              aria-describedby={problems["/name"] ? `${id}-n-e` : undefined}
            />
            {#if problems["/name"]}<p class="k-field-msg" id="{id}-n-e">{problems["/name"]}</p>{/if}
          </div>
        </div>
        <div class="k-field" class:k-field--error={query}>
          <label for="{id}-q">{m.queryField()}</label>
          <textarea
            id="{id}-q"
            class="k-textarea mono"
            rows="5"
            spellcheck="false"
            readonly={chosen !== ""}
            bind:value={() => sql, (text) => chosen === "" && (task.statements[0] = text)}
            aria-invalid={query ? "true" : undefined}
            aria-describedby={[query && `${id}-q-e`, chosen && `${id}-q-h`].filter(Boolean).join(" ") || undefined}
          ></textarea>
          {#if chosen}<p class="help" id="{id}-q-h">{m.savedCopy()}</p>{/if}
          {#if query}<p class="k-field-msg" id="{id}-q-e">{query}</p>{/if}
        </div>
        <div class="jb-when">
          <ScheduleFields
            ws={pinned ?? ws}
            id="{id}-g"
            {trigger}
            {zones}
            overlaps={false}
            problem={problems["/definition/triggers/0/expression"]}
            zoneProblem={problems["/definition/triggers/0/time_zone"]}
            onchange={(change) => Object.assign(trigger, change)}
          />
        </div>
        <RowsTo ws={pinned} {to} {tried} {missing} />
        <div class="jb-grid">
          <ComputeSelect
            {ws}
            {idIn}
            id="{id}-c"
            value={values.compute}
            problem={problems["/definition/compute"]}
            onchange={(compute) => (values.compute = compute)}
          />
          <Choice
            id="{id}-f"
            label={em.formFails()}
            value={triesOf(task)}
            options={triesOptions()}
            problem={!!(problems[`${STEP}/retries`] || problems[`${STEP}/retry_backoff_seconds`])}
            onchoose={(v) => Object.assign(task, triesFrom(v))}
          >
            {#each [["retries", "retries", em.formRetries()], ["backoff", "retry_backoff_seconds", em.formBackoff()]] as const as [field, name, label] (field)}
              {@const problem = problems[`${STEP}/${name}`]}
              <div class="k-field" class:k-field--error={problem}>
                <label for="{id}-{field}">{label}</label>
                <input
                  id="{id}-{field}"
                  class="k-input"
                  inputmode="numeric"
                  bind:value={task[field]}
                  aria-invalid={problem ? "true" : undefined}
                  aria-describedby={problem ? `${id}-${field}-e` : undefined}
                />
                {#if problem}<p class="k-field-msg" id="{id}-{field}-e">{problem}</p>{/if}
              </div>
            {/each}
          </Choice>
        </div>
      </fieldset>
    {/if}
    {#snippet notice()}
      {#if general}<ErrorState error={create.error} />{/if}
      {#each unplaced as [pointer, problem] (pointer)}
        <p class="k-field-msg" role="alert"><span class="mono">{pointer}</span>: {problem}</p>
      {/each}
    {/snippet}
  </FormDialog>
{/if}

<Leave
  bind:open={asking}
  {leaving}
  onleave={() => {
    passing = true;
    if (!leaving) onview(undefined);
  }}
/>
