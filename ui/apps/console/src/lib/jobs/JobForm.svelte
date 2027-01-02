<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The job editor, on the jobs API's shapes: name; tasks with
     their type (SQL statements or a Python file), the tasks each runs after and, under More options, retries, the
     wait before a retry and a time limit; schedules (`ScheduleFields`); then the compute and, under More options,
     the job's time limit and parameters. Problems sit at the server's JSON pointers (`form.ts`), so this form's
     checks and the server's land on the same field, and one under More options opens it. From
     1280 px a summary stands beside the form, and the buttons stay in view at every width. -->
<script lang="ts">
  import { tick, type Snippet } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import {
    afterChoices,
    check,
    DEFAULT_BACKOFF,
    emptyTask,
    emptyTrigger,
    MAX_DBT_MINUTES,
    problemsUnder,
    removeTask,
    settleKeys,
    serverProblems,
    TASK_KINDS,
    type JobFormValues,
    type Problems,
    type TaskKind,
    type TaskValues,
    unclaimed,
  } from "#lib/jobs/form.ts";
  import { zoneChoices, zoneName } from "#lib/zones.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ComputeSelect from "./ComputeSelect.svelte";
  import MoreOptions from "./MoreOptions.svelte";

  let {
    values = $bindable(),
    ws,
    editing,
    busy,
    error,
    cancel,
    onsubmit,
  }: {
    values: JobFormValues;
    ws: string;
    editing: boolean;
    busy: boolean;
    error: unknown;
    /** The Cancel link, the page's (it resolves its own route). */
    cancel: Snippet;
    /** The page's save: its promise ends with the answer (a refusal is the page's to show). */
    onsubmit: () => Promise<unknown>;
  } = $props();

  const id = $props.id();
  // A job starts with no schedule: a schedule's fields load when there is one to show.
  const scheduleFields = () => import("./ScheduleFields.svelte");
  const dbtFields = () => import("./DbtFields.svelte");
  const jobSummary = () => import("./JobSummary.svelte");
  const KIND_LABEL = {
    sql: em.kindSql,
    python: em.kindPython,
    condition: em.kindCondition,
    run_job: em.kindRunJob,
    for_each: em.kindForEach,
    container: em.kindContainer,
    ingest: em.kindIngest,
    dbt: em.kindDbt,
  };
  /** The one text field of each task type that is not SQL: its name, label and help. */
  const ONE_FIELD = {
    python: ["file", em.formFile, em.formFileHelp],
    condition: ["expression", em.formExpression, em.formExpressionHelp],
    run_job: ["job", em.formRunJob, em.formRunJobHelp],
  } as const;
  /** What the form says of a task type that it sends back as it was saved. */
  const KEPT: Partial<Record<TaskKind, () => string>> = {
    ingest: em.formIngestKept,
    container: em.formContainerKept,
    for_each: em.formForEachHelp,
  };
  /** Whether the type `k` can be chosen for a task: SQL and dbt always, any other when the task holds what it needs. */
  const offered = (t: TaskValues, k: TaskKind) =>
    t.kind === k ||
    {
      sql: true,
      dbt: true,
      python: t.file,
      condition: t.expression,
      run_job: t.job,
      for_each: t.saved?.items,
      container: t.saved?.image,
      ingest: t.saved?.ingest,
    }[k];
  let tried = $state(false);
  const checked = $derived(check(values));
  const server = $derived<Problems>(
    error instanceof ApiError && error.status === 400 ? serverProblems(error.body?.details) : {},
  );
  const problems = $derived<Problems>({ ...(tried ? checked : {}), ...server });
  // An error that names no field is shown above the form; one that does sits at its field, or in the callout when the
  // form has no such field.
  const unplaced = $derived(unclaimed(problems, values));
  const general = $derived(error !== null && error !== undefined && Object.keys(server).length === 0);
  const browserZones = Intl.supportedValuesOf("timeZone");
  // The saved schedules' zones stay choosable even when this browser does not list them.
  const zones = $derived(
    zoneChoices(
      browserZones,
      values.triggers.map((t) => t.timeZone),
    ),
  );
  const here = zoneName(Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");

  /** The `aria-describedby` of a field: its problem, then its help. */
  const described = (key: string, pointer: string, help = false) =>
    [problemsUnder(problems, pointer).length > 0 ? `${id}-${key}-e` : "", help ? `${id}-${key}-h` : ""]
      .filter(Boolean)
      .join(" ") || undefined;
  const invalid = (pointer: string) => (problemsUnder(problems, pointer).length > 0 ? "true" : undefined);

  /** A field's line in a closed More options, unless it holds nothing or its default. */
  const line = (label: () => string, value: string, usual = "") =>
    ["", usual].includes(value.trim()) ? [] : [em.formSet({ label: label(), value: value.trim() })];
  /** What a task's closed More options hold, beyond the defaults. */
  const taskSet = (t: TaskValues) => [
    ...line(em.formRetries, t.retries, "0"),
    ...line(em.formBackoff, t.backoff, String(DEFAULT_BACKOFF)),
    ...line(em.formTimeLimit, t.timeoutMin),
  ];
  const jobSet = $derived([
    ...line(em.formJobTimeLimit, values.timeoutMin),
    ...line(em.formParameters, String(values.parameters.length), "0"),
  ]);

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    tried = true;
    const current = e.currentTarget as HTMLFormElement;
    if (Object.keys(check(values)).length > 0) {
      await tick(); // the problems are drawn first, so the first one's field can take focus
      current.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
      return;
    }
    answered = false;
    await onsubmit().catch(() => undefined);
    answered = true;
  }

  // The server's answer reaches this form a task after the save's promise ends: once its problems are drawn, the
  // first field it names takes focus, unless the person has moved on to another field meanwhile.
  let form = $state<HTMLFormElement>();
  let answered = $state(false);
  $effect(() => {
    if (!answered || !form || Object.keys(server).length === 0) return;
    const root = form;
    void tick().then(() => {
      answered = false;
      const at = document.activeElement;
      if (at && at !== document.body && root.contains(at) && at.matches("input, select, textarea")) return;
      root.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
    });
  });

  function addTask() {
    const used = new Set(values.tasks.map((t) => t.key.trim()));
    let n = values.tasks.length + 1;
    while (used.has(`task_${n}`)) n++;
    const last = values.tasks.at(-1)?.key.trim();
    const task = emptyTask(`task_${n}`);
    if (last) task.after = [last];
    values.tasks.push(task);
    void tick().then(() => document.getElementById(`${id}-t${values.tasks.length - 1}-key`)?.focus());
  }
  function dropTask(i: number) {
    removeTask(values, i);
    void tick().then(() => document.getElementById(`${id}-add-task`)?.focus());
  }
  function toggleAfter(i: number, key: string, on: boolean) {
    const t = values.tasks[i];
    if (!t) return;
    t.after = on ? [...t.after, key] : t.after.filter((k) => k !== key);
  }
</script>

{#snippet problem(key: string, pointer: string)}
  {#if invalid(pointer)}
    <p class="k-field-msg" id="{id}-{key}-e">{problemsUnder(problems, pointer).join(" ")}</p>
  {/if}
{/snippet}

<form class="stack jb-form k-measure--side" novalidate onsubmit={submit} bind:this={form}>
  {#if general}<ErrorState {error} />{/if}
  {#if tried && Object.keys(problems).length > 0}
    <div class="k-callout k-callout--warn" role="alert">
      <p>{em.formProblems({ count: Object.keys(problems).length })}</p>
      {#each unplaced as [pointer, problem] (pointer)}<p><span class="mono">{pointer}</span>: {problem}</p>{/each}
    </div>
  {/if}
  <div class="k-cols">
    <!-- Disabled while a save is pending: a value typed then would be lost to the answer. -->
    <fieldset class="stack" disabled={busy}>
      <section class="k-panel" aria-labelledby="{id}-basics">
        <div class="k-panel-head"><h2 id="{id}-basics">{em.formBasics()}</h2></div>
        <div class="k-panel-body stack">
          <div class="k-field" class:k-field--error={invalid("/name")}>
            <label for="{id}-name">{em.colName()}</label>
            <input
              id="{id}-name"
              class="k-input mono"
              bind:value={values.name}
              autocomplete="off"
              spellcheck="false"
              maxlength="128"
              aria-invalid={invalid("/name")}
              aria-describedby={described("name", "/name")}
            />
            {@render problem("name", "/name")}
          </div>
        </div>
      </section>

      <section class="k-panel" aria-labelledby="{id}-tasks">
        <div class="k-panel-head">
          <h2 id="{id}-tasks">{em.formTasks({ count: values.tasks.length })}</h2>
        </div>
        <div class="k-panel-body stack">
          {#if problems["/definition/tasks"]}<p class="k-field-msg">{problems["/definition/tasks"]}</p>{/if}
          {#each values.tasks as task, i (i)}
            {@const at = `/definition/tasks/${i}`}
            {@const choices = afterChoices(values, i)}
            {@const ap = `${at}/after`}
            <fieldset class="jb-form-task stack" aria-labelledby="{id}-t{i}-legend">
              <div class="jb-task-head">
                <h3 id="{id}-t{i}-legend">{em.formTask({ n: i + 1, key: task.key.trim() || em.formTaskUnnamed() })}</h3>
                {#if values.tasks.length > 1}
                  <button type="button" class="k-btn k-btn--ghost k-btn--sm" onclick={() => dropTask(i)}>
                    {em.formRemoveTask({ key: task.key.trim() || String(i + 1) })}
                  </button>
                {/if}
              </div>
              <div class="jb-grid">
                <div class="k-field" class:k-field--error={invalid(`${at}/key`)}>
                  <label for="{id}-t{i}-key">{em.formKey()}</label>
                  <input
                    id="{id}-t{i}-key"
                    class="k-input mono"
                    bind:value={task.key}
                    onchange={() => settleKeys(values)}
                    autocomplete="off"
                    spellcheck="false"
                    maxlength="64"
                    aria-invalid={invalid(`${at}/key`)}
                    aria-describedby={described(`t${i}-key`, `${at}/key`)}
                  />
                  {@render problem(`t${i}-key`, `${at}/key`)}
                </div>
                <div class="k-field" class:k-field--error={invalid(`${at}/kind`)}>
                  <label for="{id}-t{i}-kind">{em.formKind()}</label>
                  <!-- The form offers no new Python task yet, and it cannot set the branches of a condition task:
                       only a task saved as one of these (it has a file, an expression, a job or items) shows the type. An ingest
                       or container task likewise, and the form sends what it says back as it was saved. -->
                  <select
                    id="{id}-t{i}-kind"
                    class="k-select"
                    bind:value={task.kind}
                    aria-invalid={invalid(`${at}/kind`)}
                    aria-describedby={described(`t${i}-kind`, `${at}/kind`)}
                  >
                    {#each TASK_KINDS.filter((k) => offered(task, k)) as k (k)}
                      <option value={k}>
                        {KIND_LABEL[k]()}
                      </option>
                    {/each}
                  </select>
                  {@render problem(`t${i}-kind`, `${at}/kind`)}
                </div>
              </div>
              {#if task.kind === "sql"}
                {@const sp = `${at}/statements`}
                <div class="k-field" class:k-field--error={invalid(sp)}>
                  {#each task.statements.keys() as s (s)}
                    <div class="jb-statement">
                      <label for="{id}-t{i}-s{s}">{em.formStatement({ n: s + 1 })}</label>
                      <textarea
                        id="{id}-t{i}-s{s}"
                        class="k-textarea mono"
                        rows="3"
                        spellcheck="false"
                        bind:value={task.statements[s]}
                        aria-invalid={invalid(sp)}
                        aria-describedby={described(`t${i}-st`, sp)}></textarea>
                      {#if task.statements.length > 1}
                        <button
                          type="button"
                          class="k-btn k-btn--ghost k-btn--sm"
                          onclick={() => task.statements.splice(s, 1)}
                        >
                          {em.formRemoveStatement({ n: s + 1 })}
                        </button>
                      {/if}
                    </div>
                  {/each}
                  <button type="button" class="k-btn k-btn--sm jb-add" onclick={() => task.statements.push("")}>
                    {em.formAddStatement()}
                  </button>
                  {@render problem(`t${i}-st`, sp)}
                </div>
              {:else if task.kind === "dbt"}
                <!-- Loaded with the first dbt task: most jobs have none (U6's page budget). -->
                <Lazy load={dbtFields} loading={Loading}>
                  {#snippet children(DbtFields)}
                    <DbtFields
                      id="{id}-t{i}-dbt"
                      dbt={task.dbt}
                      problem={(field) => problems[`${at}/dbt/${field}`]}
                      onchange={(change) => Object.assign(task.dbt, change)}
                    />
                  {/snippet}
                </Lazy>
              {:else if KEPT[task.kind]}
                <p class="help">{KEPT[task.kind]?.()}</p>
              {:else}
                {@const [f, label, help] = ONE_FIELD[task.kind as keyof typeof ONE_FIELD]}
                {@const fp = `${at}/${f}`}
                <div class="k-field" class:k-field--error={invalid(fp)}>
                  <label for="{id}-t{i}-{f}">{label()}</label>
                  <input
                    id="{id}-t{i}-{f}"
                    class="k-input mono"
                    bind:value={task[f]}
                    autocomplete="off"
                    spellcheck="false"
                    aria-invalid={invalid(fp)}
                    aria-describedby={described(`t${i}-${f}`, fp, true)}
                  />
                  <p class="help" id="{id}-t{i}-{f}-h">{help()}</p>
                  {@render problem(`t${i}-${f}`, fp)}
                </div>
              {/if}
              {#if choices.length > 0 || task.after.length > 0}
                <fieldset
                  class="k-field"
                  class:k-field--error={invalid(ap)}
                  aria-describedby={described(`t${i}-after`, ap)}
                >
                  <legend class="k-label">{em.formAfter()}</legend>
                  <div class="jb-checks">
                    {#each [...new Set([...choices, ...task.after])] as key (key)}
                      <label class="k-check jb-check">
                        <input
                          type="checkbox"
                          checked={task.after.includes(key)}
                          onchange={(e) => toggleAfter(i, key, e.currentTarget.checked)}
                        />
                        <span class="mono">{key}</span>
                      </label>
                    {/each}
                  </div>
                  {@render problem(`t${i}-after`, ap)}
                </fieldset>
              {/if}
              <MoreOptions
                set={taskSet(task)}
                problem={["retries", "retry_backoff_seconds", "timeout_seconds"].some((f) => invalid(`${at}/${f}`))}
              >
                <div class="jb-grid jb-grid--3">
                  {#each [["retries", "retries", em.formRetries(), ""], ["backoff", "retry_backoff_seconds", em.formBackoff(), em.formBackoffHelp()], ["timeoutMin", "timeout_seconds", em.formTimeLimit(), task.kind === "dbt" ? em.formDbtTimeLimitHelp( { max: MAX_DBT_MINUTES } ) : em.formTimeLimitHelp()]] as const as [field, name, label, help] (field)}
                    {@const p = `${at}/${name}`}
                    <div class="k-field" class:k-field--error={invalid(p)}>
                      <label for="{id}-t{i}-{field}">{label}</label>
                      <input
                        id="{id}-t{i}-{field}"
                        class="k-input jb-num"
                        inputmode={field === "timeoutMin" ? "decimal" : "numeric"}
                        bind:value={task[field]}
                        aria-invalid={invalid(p)}
                        aria-describedby={described(`t${i}-${field}`, p, help !== "")}
                      />
                      {#if help}<p class="help" id="{id}-t{i}-{field}-h">{help}</p>{/if}
                      {@render problem(`t${i}-${field}`, p)}
                    </div>
                  {/each}
                </div>
              </MoreOptions>
            </fieldset>
          {/each}
          <div>
            <button type="button" id="{id}-add-task" class="k-btn" onclick={addTask}>{em.formAddTask()}</button>
          </div>
        </div>
      </section>

      <section class="k-panel" aria-labelledby="{id}-when">
        <div class="k-panel-head"><h2 id="{id}-when">{em.formWhen()}</h2></div>
        <div class="k-panel-body stack">
          {#if problems["/definition/triggers"]}<p class="k-field-msg">{problems["/definition/triggers"]}</p>{/if}
          {#if values.triggers.length === 0}<p class="help">{em.formManualOnly()}</p>{/if}
          {#each values.triggers as trigger, i (trigger)}
            {@const at = `/definition/triggers/${i}`}
            <fieldset class="jb-form-task stack" aria-labelledby="{id}-g{i}-legend">
              <div class="jb-task-head">
                <h3 id="{id}-g{i}-legend">{em.formSchedule({ n: i + 1 })}</h3>
                <button type="button" class="k-btn k-btn--ghost k-btn--sm" onclick={() => values.triggers.splice(i, 1)}>
                  {em.formRemoveSchedule({ n: i + 1 })}
                </button>
              </div>
              <!-- Loaded with the first schedule: a new job has none (U6's page budget). -->
              <Lazy load={scheduleFields} loading={Loading}>
                {#snippet children(ScheduleFields)}
                  <ScheduleFields
                    {ws}
                    id="{id}-g{i}"
                    {trigger}
                    {zones}
                    problem={problems[`${at}/expression`]}
                    zoneProblem={problems[`${at}/time_zone`]}
                    onchange={(change) => Object.assign(trigger, change)}
                  />
                {/snippet}
              </Lazy>
            </fieldset>
          {/each}
          <div>
            <button type="button" class="k-btn" onclick={() => values.triggers.push(emptyTrigger(here))}>
              {em.formAddSchedule()}
            </button>
          </div>
        </div>
      </section>

      <section class="k-panel" aria-labelledby="{id}-settings">
        <div class="k-panel-head"><h2 id="{id}-settings">{em.formSettings()}</h2></div>
        <div class="k-panel-body stack">
          <ComputeSelect
            {ws}
            id="{id}-compute"
            value={values.compute}
            problem={problems["/definition/compute"]}
            onchange={(compute) => (values.compute = compute)}
          />
          <MoreOptions
            set={jobSet}
            problem={invalid("/definition/timeout_seconds") !== undefined ||
              problemsUnder(problems, "/definition/parameters").length > 0}
          >
            <div class="k-field" class:k-field--error={invalid("/definition/timeout_seconds")}>
              <label for="{id}-timeout">{em.formJobTimeLimit()}</label>
              <input
                id="{id}-timeout"
                class="k-input jb-num"
                inputmode="decimal"
                bind:value={values.timeoutMin}
                aria-invalid={invalid("/definition/timeout_seconds")}
                aria-describedby={described("timeout", "/definition/timeout_seconds", true)}
              />
              <p class="help" id="{id}-timeout-h">{em.formTimeLimitHelp()}</p>
              {@render problem("timeout", "/definition/timeout_seconds")}
            </div>
            <fieldset class="k-field stack">
              <legend class="k-label">{em.formParameters()}</legend>
              {#each values.parameters as param, i (i)}
                {@const p = `/definition/parameters/${i}`}
                <div class="jb-param" class:k-field--error={invalid(p)}>
                  <div class="k-field">
                    <label for="{id}-p{i}-name">{em.formParameterName({ n: i + 1 })}</label>
                    <input
                      id="{id}-p{i}-name"
                      class="k-input mono"
                      bind:value={param.name}
                      autocomplete="off"
                      spellcheck="false"
                      aria-invalid={invalid(p)}
                      aria-describedby={described(`p${i}`, p)}
                    />
                  </div>
                  <div class="k-field">
                    <label for="{id}-p{i}-value">{em.formParameterValue({ n: i + 1 })}</label>
                    <input id="{id}-p{i}-value" class="k-input mono" bind:value={param.value} autocomplete="off" />
                  </div>
                  <button
                    type="button"
                    class="k-btn k-btn--ghost k-btn--sm"
                    onclick={() => values.parameters.splice(i, 1)}
                  >
                    {em.formRemoveParameter({ n: i + 1 })}
                  </button>
                  {@render problem(`p${i}`, p)}
                </div>
              {/each}
              <div>
                <button
                  type="button"
                  class="k-btn k-btn--sm"
                  onclick={() => values.parameters.push({ name: "", value: "" })}
                >
                  {em.formAddParameter()}
                </button>
              </div>
            </fieldset>
          </MoreOptions>
        </div>
      </section>
    </fieldset>
    <!-- After the form: it repeats the fields, and only a wide window shows it (U6's page budget). -->
    <Lazy load={jobSummary}>
      {#snippet children(JobSummary)}<JobSummary {values} />{/snippet}
    </Lazy>
  </div>

  <div class="row jb-actions">
    {@render cancel()}
    <button class="k-btn k-btn--primary" disabled={busy}>
      {busy ? em.formSaving() : editing ? em.formSave() : em.formCreate()}
    </button>
  </div>
</form>
