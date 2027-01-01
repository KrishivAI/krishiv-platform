<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What stands beside the job's steps: the fields of the chosen step, or the settings of the job (its name, when and
     where it runs). Problems sit at the server's JSON pointers (`form.ts`), so the form's checks and the server's land
     on the same field. Render it keyed by `part`. -->
<script lang="ts">
  import type { IdIn } from "#lib/computes/queries.ts";
  import {
    emptyTrigger,
    OVERLAPS,
    problemsUnder,
    TASK_KINDS,
    type JobFormValues,
    type Overlap,
    type Problems,
    type TaskValues,
  } from "#lib/jobs/form.ts";
  import { limitOptions, triesFrom, triesOf, triesOptions } from "#lib/jobs/fails.ts";
  import { ownZone, zoneChoices } from "#lib/zones.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  // Apart, so that the page does not wait for texts that only this part shows.
  import * as ep from "#lib/i18n/gen/jobs-edit-part.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Choice from "./Choice.svelte";
  import ComputeSelect from "./ComputeSelect.svelte";
  import { KIND_LABEL } from "./kinds.ts";
  import MoreOptions from "./MoreOptions.svelte";
  import type { Ask, Part } from "./part.ts";
  import ScheduleFields from "./ScheduleFields.svelte";
  import { startsText } from "./settings.ts";
  import { afterChoices, removeTask, settleKeys } from "./steps.ts";

  let {
    values = $bindable(),
    ws,
    idIn,
    part,
    problems,
    disabled,
    ask,
    onfocused,
    onremove,
  }: {
    values: JobFormValues;
    ws: string;
    /** Of a new job: the workspace it is saved in. */
    idIn: IdIn | undefined;
    /** A step by its place, or the job's settings. */
    part: Part;
    problems: Problems;
    disabled: boolean;
    /** The field to go to, once it is drawn. */
    ask: Ask | undefined;
    onfocused: () => void;
    onremove: (remove: typeof removeTask) => void;
  } = $props();

  const id = $props.id();
  /** The one text field of each step type that is not SQL: its name, label and help. */
  const ONE_FIELD = {
    python: ["file", ep.formFile, ep.formFileHelp],
    condition: ["expression", ep.formExpression, ep.formExpressionHelp],
    run_job: ["job", ep.formRunJob, ep.formRunJobHelp],
  } as const;

  const task = $derived(part === "settings" ? undefined : values.tasks[part]);
  // The server does not run Python steps yet, and the form cannot set the branches of a condition: only a step saved as
  // one of these (it has a file, an expression, a job, items) offers its type. An ingest or a container step likewise,
  // and the form sends its definition back as it was saved.
  const kindsOf = (t: TaskValues) =>
    TASK_KINDS.filter(
      (k) =>
        k === "sql" ||
        t.kind === k ||
        (k === "python" && t.file !== "") ||
        (k === "condition" && t.expression !== "") ||
        (k === "run_job" && t.job !== "") ||
        (k === "for_each" && t.saved?.items !== undefined) ||
        (k === "ingest" && t.saved?.ingest) ||
        (k === "container" && t.saved?.image),
    );

  /** These run nothing themselves, and the server refuses tries and a time limit on them. */
  const runsNothing = (kind: string) => kind === "condition" || kind === "for_each";
  /** What was typed for another type would be sent from fields that no longer show. */
  function kindChosen(t: TaskValues, kind: string) {
    if (runsNothing(kind)) Object.assign(t, { retries: "0", backoff: "", timeoutMin: "" });
  }

  const browserZones = Intl.supportedValuesOf("timeZone");
  // The saved schedules' zones stay choosable even when this browser does not list them.
  const zones = $derived(
    zoneChoices(
      browserZones,
      values.triggers.flatMap((t) => (t.saved ? [] : [t.timeZone])),
    ),
  );
  const here = $derived(ownZone());

  /** The `aria-describedby` of a field: its problem, then its help. */
  const described = (key: string, pointer: string, help = false) =>
    [problemsUnder(problems, pointer).length > 0 ? `${id}-${key}-e` : "", help ? `${id}-${key}-h` : ""]
      .filter(Boolean)
      .join(" ") || undefined;
  const invalid = (pointer: string) => (problemsUnder(problems, pointer).length > 0 ? "true" : undefined);

  const OVERLAP_LABELS: Record<Overlap, () => string> = {
    skip: em.formOverlapSkip,
    queue: em.formOverlapQueue,
    replace: em.formOverlapReplace,
  };
  const overlapLabel = (i: number) => (values.triggers.length > 1 ? ep.formOverlapOf({ n: i + 1 }) : em.formOverlap());
  const jobSet = $derived([
    ...values.triggers.flatMap((t, i) =>
      t.overlap === "skip" ? [] : [ep.formSet({ label: overlapLabel(i), value: OVERLAP_LABELS[t.overlap]() })],
    ),
    ...(values.timeoutMin.trim() !== ""
      ? [ep.formSet({ label: ep.formJobTimeLimit(), value: values.timeoutMin.trim() })]
      : []),
    ...(values.parameters.length > 0
      ? [ep.formSet({ label: ep.formParameters(), value: String(values.parameters.length) })]
      : []),
  ]);

  function toggleAfter(t: TaskValues, key: string, on: boolean) {
    t.after = on ? [...t.after, key] : t.after.filter((k) => k !== key);
  }

  // A field under a closed part, or in one that has just opened, is drawn a moment later.
  let root = $state<HTMLElement>();
  $effect(() => {
    if (!ask || !root || disabled) return;
    const [from, to] = [root, ask];
    let left = 20;
    let frame = requestAnimationFrame(function look() {
      const field = from.querySelector<HTMLElement>(
        to.at === "statement"
          ? `#${CSS.escape(`${id}-s${to.statement - 1}`)}`
          : to.at === "problem"
            ? "[aria-invalid=true], [data-problem]"
            : "input",
      );
      if (field) {
        field.scrollIntoView({ block: "nearest" });
        field.focus({ preventScroll: true });
        onfocused();
      } else if (left-- > 0) frame = requestAnimationFrame(look);
      else onfocused();
    });
    return () => cancelAnimationFrame(frame);
  });
</script>

{#snippet number(t: TaskValues, at: string, field: "retries" | "backoff" | "timeoutMin", name: string, label: string)}
  {@const p = `${at}/${name}`}
  <div class="k-field" class:k-field--error={invalid(p)}>
    <label for="{id}-{field}">{label}</label>
    <input
      id="{id}-{field}"
      class="k-input"
      inputmode={field === "timeoutMin" ? "decimal" : "numeric"}
      bind:value={t[field]}
      aria-invalid={invalid(p)}
      aria-describedby={described(field, p, field === "backoff")}
    />
    {#if field === "backoff"}<p class="help" id="{id}-{field}-h">{ep.formBackoffHelp()}</p>{/if}
    {#if invalid(p)}<p class="k-field-msg" id="{id}-{field}-e">{problems[p]}</p>{/if}
  </div>
{/snippet}

<div class="jb-form jb-fields" bind:this={root}>
  <!-- Disabled while a save is pending: a value typed then would be lost to the answer. -->
  <fieldset class="stack" {disabled}>
    {#if task}
      {@const at = `/definition/tasks/${part}`}
      {@const choices = afterChoices(values, Number(part))}
      {@const ap = `${at}/after`}
      <div class="k-field" class:k-field--error={invalid(`${at}/key`)}>
        <label for="{id}-key">{ep.formKey()}</label>
        <input
          id="{id}-key"
          class="k-input"
          bind:value={task.key}
          onchange={() => settleKeys(values)}
          autocomplete="off"
          spellcheck="false"
          maxlength="64"
          aria-invalid={invalid(`${at}/key`)}
          aria-describedby={described("key", `${at}/key`)}
        />
        {#if invalid(`${at}/key`)}<p class="k-field-msg" id="{id}-key-e">{problems[`${at}/key`]}</p>{/if}
      </div>
      {@const kinds = kindsOf(task)}
      {#if kinds.length > 1 || invalid(`${at}/kind`)}
        <div class="k-field" class:k-field--error={invalid(`${at}/kind`)}>
          <label for="{id}-kind">{ep.formKind()}</label>
          <select
            id="{id}-kind"
            class="k-select"
            bind:value={task.kind}
            onchange={(e) => kindChosen(task, e.currentTarget.value)}
            aria-invalid={invalid(`${at}/kind`)}
            aria-describedby={described("kind", `${at}/kind`)}
          >
            {#each kinds as k (k)}<option value={k}>{KIND_LABEL[k]()}</option>{/each}
          </select>
          {#if invalid(`${at}/kind`)}<p class="k-field-msg" id="{id}-kind-e">{problems[`${at}/kind`]}</p>{/if}
        </div>
      {/if}
      {#if task.kind === "sql"}
        {@const sp = `${at}/statements`}
        <div class="k-field" class:k-field--error={invalid(sp)}>
          {#each task.statements.keys() as s (s)}
            <div class="jb-statement">
              <label class="k-label" for="{id}-s{s}">{ep.formStatement({ n: s + 1 })}</label>
              <textarea
                id="{id}-s{s}"
                class="k-textarea mono"
                rows="6"
                spellcheck="false"
                bind:value={task.statements[s]}
                aria-invalid={invalid(sp)}
                aria-describedby={described("st", sp)}></textarea>
              {#if task.statements.length > 1}
                <button type="button" class="k-btn k-btn--ghost k-btn--sm" onclick={() => task.statements.splice(s, 1)}>
                  {ep.formRemoveStatement({ n: s + 1 })}
                </button>
              {/if}
            </div>
          {/each}
          {#if invalid(sp)}<p class="k-field-msg" id="{id}-st-e">{problemsUnder(problems, sp).join(" ")}</p>{/if}
          <button type="button" class="k-btn k-btn--sm jb-add" onclick={() => task.statements.push("")}>
            {ep.formAddStatement()}
          </button>
        </div>
      {:else if task.kind === "ingest"}
        <p class="help">{ep.formIngestKept()}</p>
      {:else if task.kind === "container"}
        <p class="help">{ep.formContainerKept()}</p>
      {:else if task.kind === "for_each"}
        <p class="help">{ep.formForEachHelp()}</p>
      {:else}
        {@const [f, label, help] = ONE_FIELD[task.kind]}
        {@const fp = `${at}/${f}`}
        <div class="k-field" class:k-field--error={invalid(fp)}>
          <label for="{id}-{f}">{label()}</label>
          <input
            id="{id}-{f}"
            class="k-input mono"
            bind:value={task[f]}
            autocomplete="off"
            spellcheck="false"
            aria-invalid={invalid(fp)}
            aria-describedby={described(f, fp, true)}
          />
          <p class="help" id="{id}-{f}-h">{help()}</p>
          {#if invalid(fp)}<p class="k-field-msg" id="{id}-{f}-e">{problems[fp]}</p>{/if}
        </div>
      {/if}
      {#if choices.length > 0 || task.after.length > 0}
        <fieldset class="k-field" class:k-field--error={invalid(ap)} aria-describedby={described("after", ap)}>
          <legend class="k-label">{ep.formAfter()}</legend>
          <div class="jb-checks">
            {#each [...new Set([...choices, ...task.after])] as key, n (key)}
              <label class="k-check jb-check">
                <input
                  type="checkbox"
                  checked={task.after.includes(key)}
                  aria-invalid={n === 0 ? invalid(ap) : undefined}
                  onchange={(e) => toggleAfter(task, key, e.currentTarget.checked)}
                />
                <span>{key}</span>
              </label>
            {/each}
          </div>
          {#if invalid(ap)}
            <p class="k-field-msg" id="{id}-after-e">{problemsUnder(problems, ap).join(" ")}</p>
          {/if}
        </fieldset>
      {/if}
      {#if !runsNothing(task.kind)}
        <Choice
          id="{id}-fails"
          label={em.formFails()}
          value={triesOf(task)}
          options={triesOptions()}
          problem={!!(invalid(`${at}/retries`) || invalid(`${at}/retry_backoff_seconds`))}
          onchoose={(v) => Object.assign(task, triesFrom(v))}
        >
          {@render number(task, at, "retries", "retries", em.formRetries())}
          {@render number(task, at, "backoff", "retry_backoff_seconds", em.formBackoff())}
        </Choice>
        <Choice
          id="{id}-limit"
          label={ep.formStopAfter()}
          value={task.timeoutMin.trim()}
          options={limitOptions(locale(), task.kind)}
          problem={!!invalid(`${at}/timeout_seconds`)}
          onchoose={(v) => (task.timeoutMin = v)}
        >
          {@render number(task, at, "timeoutMin", "timeout_seconds", ep.formTimeLimit())}
        </Choice>
      {/if}
      <button type="button" class="k-btn k-btn--ghost jb-remove" onclick={() => onremove(removeTask)}>
        {ep.formRemoveTask()}
      </button>
    {:else}
      <div class="k-field" class:k-field--error={invalid("/name")}>
        <label for="{id}-name">{em.colName()}</label>
        <input
          id="{id}-name"
          class="k-input"
          bind:value={values.name}
          placeholder={em.formNameExample()}
          autocomplete="off"
          spellcheck="false"
          maxlength="128"
          aria-invalid={invalid("/name")}
          aria-describedby={described("name", "/name")}
        />
        {#if invalid("/name")}<p class="k-field-msg" id="{id}-name-e">{problems["/name"]}</p>{/if}
      </div>

      {#if problems["/definition/triggers"]}<p class="k-field-msg">{problems["/definition/triggers"]}</p>{/if}
      {#each values.triggers as trigger, i (trigger)}
        {@const at = `/definition/triggers/${i}`}
        {@const several = values.triggers.length > 1}
        <fieldset class="jb-form-task stack" aria-label={ep.formSchedule({ n: i + 1 })}>
          {#if several}<h3>{ep.formSchedule({ n: i + 1 })}</h3>{/if}
          {#if trigger.saved}
            <p>{startsText([trigger.saved], locale()).join("")}</p>
            <p class="help">{ep.formTriggerKept()}</p>
          {:else}
            <ScheduleFields
              {ws}
              id="{id}-g{i}"
              {trigger}
              {zones}
              overlaps={false}
              problem={problems[`${at}/expression`]}
              zoneProblem={problems[`${at}/time_zone`]}
              onchange={(change) => Object.assign(trigger, change)}
            />
          {/if}
          <button
            type="button"
            class="k-btn k-btn--ghost k-btn--sm jb-add"
            onclick={() => values.triggers.splice(i, 1)}
          >
            {several ? ep.formRemoveSchedule({ n: i + 1 }) : ep.formByHand()}
          </button>
        </fieldset>
      {:else}
        <p class="help">{ep.formManualOnly()}</p>
      {/each}
      <button type="button" class="k-btn k-btn--sm jb-add" onclick={() => values.triggers.push(emptyTrigger(here))}>
        {ep.formAddSchedule()}
      </button>

      <ComputeSelect
        {ws}
        {idIn}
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
        {#each values.triggers as trigger, i (trigger)}
          {#if !trigger.saved}
            <div class="k-field">
              <label for="{id}-overlap{i}">{overlapLabel(i)}</label>
              <select id="{id}-overlap{i}" class="k-select" bind:value={trigger.overlap}>
                {#each OVERLAPS as o (o)}<option value={o}>{OVERLAP_LABELS[o]()}</option>{/each}
              </select>
            </div>
          {/if}
        {/each}
        <div class="k-field" class:k-field--error={invalid("/definition/timeout_seconds")}>
          <label for="{id}-timeout">{ep.formJobTimeLimit()}</label>
          <input
            id="{id}-timeout"
            class="k-input"
            inputmode="decimal"
            bind:value={values.timeoutMin}
            aria-invalid={invalid("/definition/timeout_seconds")}
            aria-describedby={described("timeout", "/definition/timeout_seconds", true)}
          />
          <p class="help" id="{id}-timeout-h">{ep.formTimeLimitHelp()}</p>
          {#if invalid("/definition/timeout_seconds")}
            <p class="k-field-msg" id="{id}-timeout-e">{problems["/definition/timeout_seconds"]}</p>
          {/if}
        </div>
        <fieldset class="k-field stack">
          <legend class="k-label">{ep.formParameters()}</legend>
          {#each values.parameters as param, i (i)}
            {@const p = `/definition/parameters/${i}`}
            <div class="jb-param" class:k-field--error={invalid(p)}>
              <div class="k-field">
                <label for="{id}-p{i}-name">{ep.formParameterName({ n: i + 1 })}</label>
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
                <label for="{id}-p{i}-value">{ep.formParameterValue({ n: i + 1 })}</label>
                <input id="{id}-p{i}-value" class="k-input mono" bind:value={param.value} autocomplete="off" />
              </div>
              <button
                type="button"
                class="k-btn k-btn--ghost k-btn--sm jb-add"
                onclick={() => values.parameters.splice(i, 1)}
              >
                {ep.formRemoveParameter({ n: i + 1 })}
              </button>
              {#if invalid(p)}<p class="k-field-msg" id="{id}-p{i}-e">{problems[p]}</p>{/if}
            </div>
          {/each}
          <button
            type="button"
            class="k-btn k-btn--sm jb-add"
            onclick={() => values.parameters.push({ name: "", value: "" })}
          >
            {ep.formAddParameter()}
          </button>
        </fieldset>
      </MoreOptions>
    {/if}
  </fieldset>
</div>
