<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The job editor, on the jobs API's shapes: the page's head with Save, the job's steps, and beside them the fields of
     the chosen step or the job's settings (`JobPart`). On a phone the settings stand under the steps, and a step is a
     page of its own. Problems are held by JSON pointer (`form.ts`): the form's checks and the server's take the person
     to the same field, in the part that has it. -->
<script lang="ts">
  import type { IdIn } from "#lib/computes/queries.ts";
  import { goto } from "$app/navigation";
  import { page } from "$app/state";
  import { onMount, tick, type Snippet } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { computeText } from "#lib/jobs/compute-choice.ts";
  import {
    check,
    emptyTask,
    removeTask,
    serverProblems,
    unclaimed,
    type JobFormValues,
    type Problems,
  } from "#lib/jobs/form.ts";
  import { KIND_ICON, KIND_LABEL } from "#lib/jobs/kinds.ts";
  import LeaveGuard from "#lib/jobs/LeaveGuard.svelte";
  import { partOf, partToFix, type Ask, type Part } from "#lib/jobs/part.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import { loadPart } from "#lib/nav.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  let {
    values = $bindable(),
    ws,
    idIn,
    title,
    lead,
    help,
    back,
    cancel,
    start,
    unchosen,
    changed,
    busy,
    saved = false,
    readonly = false,
    error,
    notes,
    onsubmit,
  }: {
    values: JobFormValues;
    ws: string;
    /** Of a new job: the workspace it is saved in. */
    idIn?: IdIn | undefined;
    title: string;
    lead?: string | undefined;
    help?: string | undefined;
    back?: { href: string; label: string } | undefined;
    /** Where Cancel leads. */
    cancel: string;
    /** The step to open at, by its key, and its statement from 1: the one that broke a run. */
    start?: { step: string | null; statement: number };
    /** Where a new job runs while nobody chose a compute, once that is known. */
    unchosen?: string | undefined;
    /** Something is typed that is not saved: leaving asks first. */
    changed: boolean;
    busy: boolean;
    /** The save is done, and the page moves on: that asks nothing. */
    saved?: boolean;
    /** It is shown, not changed: a project deploys it. */
    readonly?: boolean;
    error: unknown;
    /** Between the head and the steps. */
    notes?: Snippet;
    /** The page's save: its promise ends with the answer (a refusal is the page's to show). */
    onsubmit: () => Promise<unknown>;
  } = $props();

  const id = $props.id();
  // Only a job without steps needs it.
  const empty = () => import("#lib/states/Empty.svelte");
  const jobPart = () => import("./JobPart.svelte");
  const graph = () => import("#lib/ui/flow/Graph.svelte");
  const phone = new MediaQuery("(max-width: 767px)", false);
  /** Below this the picture of the steps does not fit: they are rows. */
  const rows = new MediaQuery("(max-width: 819px)", false);

  let chosen = $state<Part>("settings");
  let ask = $state.raw<Ask>();
  const step = $derived(chosen === "settings" ? undefined : values.tasks[chosen]);
  const stepName = $derived(step?.key.trim() || em.formTaskUnnamed());
  // Someone else's version put under this one can have other steps before the chosen one (`rebase.ts`).
  let steps = values.tasks;
  $effect.pre(() => {
    if (values.tasks === steps) return;
    const at = typeof chosen === "number" ? steps[chosen]?.known : undefined;
    steps = values.tasks;
    const i = steps.findIndex((t) => t.known === at);
    chosen = i < 0 ? "settings" : i;
  });
  /** On a phone: the chosen step has the page. */
  const alone = $derived(phone.current && step !== undefined && page.state.jobStep === true);
  const shown = $derived<Part>(step === undefined || (phone.current && !alone) ? "settings" : chosen);

  function open(part: Part, to?: Ask) {
    chosen = part;
    ask = to;
    if (phone.current) {
      if (part !== "settings" && !page.state.jobStep) {
        // The same address: the phone's own Back leaves the step and not the form.
        // eslint-disable-next-line svelte/no-navigation-without-resolve -- this page
        void goto(page.url.href, { state: { jobStep: true }, shallow: true });
      } else if (part === "settings" && page.state.jobStep) history.back();
    } else {
      // The frame has it already, for the section itself.
      void loadPart(() => import("#lib/frame/section-layout.svelte.ts"))
        .then(({ layout }) => layout.width.right === 0 && layout.toggle("right"))
        .catch(() => undefined);
    }
  }

  // The part's code comes with the page, so that a step opens at once.
  void loadPart(jobPart).catch(() => undefined);
  onMount(() => {
    const i = start?.step ? values.tasks.findIndex((t) => t.key === start.step) : -1;
    // A step that is no longer there opens the settings. The page's own scroll to the top and its focus come first.
    const timer = setTimeout(() => {
      const statement = Math.max(1, start?.statement || 1);
      if (i >= 0) open(i, values.tasks[i]?.kind === "sql" ? { at: "statement", statement } : { at: "name" });
      else if (!phone.current) open("settings");
    });
    return () => clearTimeout(timer);
  });

  // A step that had the page: at its start the focus goes to its title, at its end back to its row.
  let top = $state<HTMLElement>();
  let list = $state<HTMLElement>();
  let wasAlone = false;
  $effect(() => {
    const now = alone;
    if (now === wasAlone) return;
    wasAlone = now;
    void tick().then(() => {
      if (now) {
        scrollTo(0, 0);
        const heading = top?.querySelector<HTMLElement>("h1");
        heading?.setAttribute("tabindex", "-1");
        if (!ask) heading?.focus({ preventScroll: true });
      } else {
        const at = typeof chosen === "number" ? list?.querySelectorAll<HTMLElement>("button.name")[chosen] : undefined;
        if (ask) return;
        if (at) at.focus();
        else focusAdd();
      }
    });
  });
  // Without a step the button comes with code that is loaded then: it takes the focus once it is there.
  let addWaits = false;
  function focusAdd() {
    const button = document.getElementById(`${id}-add`);
    button?.focus();
    addWaits = !button;
  }
  function addShown(button: HTMLElement) {
    if (addWaits) button.focus();
    addWaits = false;
  }

  let tried = $state(false);
  const checked = $derived(check(values));
  const server = $derived<Problems>(
    error instanceof ApiError && error.status === 400 ? serverProblems(error.body?.details) : {},
  );
  const problems = $derived<Problems>({ ...(tried ? checked : {}), ...server });
  const count = $derived(Object.keys(problems).length);
  const wrong = $derived(new Set(Object.keys(problems).map(partOf)));
  // An error that names no field is shown above the steps; one that does sits at its field, or in the callout when the
  // form has no such field.
  const unplaced = $derived(unclaimed(problems, values));
  const general = $derived(error !== null && error !== undefined && Object.keys(server).length === 0);

  function toProblem(of: Problems) {
    const part = partToFix(of, values, shown);
    if (part !== undefined) open(part, { at: "problem" });
    else if (values.tasks.length === 0) focusAdd();
  }
  async function submit() {
    tried = true;
    const found = check(values);
    if (Object.keys(found).length > 0) return toProblem(found);
    answered = false;
    await onsubmit().catch(() => undefined);
    answered = true;
  }
  // The server's answer reaches this form a task after the save's promise ends: then the first field it names takes the
  // focus, unless the person has moved on to another field meanwhile.
  let answered = $state(false);
  $effect(() => {
    if (!answered || Object.keys(server).length === 0) return;
    const found = server;
    answered = false;
    if (!document.activeElement?.matches(".jb-fields :is(input, select, textarea)")) toProblem(found);
  });

  function add() {
    const used = new Set(values.tasks.map((t) => t.key.trim()));
    let n = values.tasks.length + 1;
    while (used.has(`task_${n}`)) n++;
    const last = values.tasks.at(-1)?.key.trim();
    const task = emptyTask(`task_${n}`);
    if (last) task.after = [last];
    values.tasks.push(task);
    open(values.tasks.length - 1, { at: "name" });
  }
  function remove() {
    if (typeof chosen !== "number") return;
    // On a phone this also leaves the step's page. Asked before the step is gone: without it, it has no page.
    if (alone) history.back();
    removeTask(values, chosen);
    chosen = "settings";
    void tick().then(focusAdd);
  }

  const line = (i: number) => {
    const task = values.tasks[i];
    return wrong.has(i) ? em.formNeedsChange() : task ? KIND_LABEL[task.kind]() : "";
  };
  const nodes = $derived(
    values.tasks.map((t, i) => ({
      id: String(i),
      title: t.key.trim() || em.formTaskUnnamed(),
      under: line(i),
      icon: wrong.has(i) ? ("err" as const) : KIND_ICON[t.kind],
      ...(wrong.has(i) ? { tone: "err" as const } : {}),
    })),
  );
  const edges = $derived.by(() => {
    const places = new Map(values.tasks.map((t, i) => [t.known, String(i)]));
    return values.tasks.flatMap((t, i) =>
      t.after.flatMap((key) => {
        const from = places.get(key);
        return from === undefined ? [] : [{ from, to: String(i) }];
      }),
    );
  });
  const settingsLine = $derived.by(() => {
    if (wrong.has("settings")) return em.formNeedsChange();
    const [first, second] = values.triggers;
    const when = !first
      ? em.summaryManual()
      : second
        ? em.formSchedules({ count: values.triggers.length })
        : first.saved
          ? em.summaryEvent()
          : repeatText(first.expression, locale());
    const runsOn = values.compute || unchosen;
    return runsOn === undefined ? when : `${when} · ${computeText(runsOn)}`;
  });

  showSection("right", () =>
    alone ? undefined : { label: shown === "settings" ? em.formSettings() : stepName, body: part, phone: true },
  );
</script>

{#snippet part()}
  <Lazy load={jobPart} loading={Loading}>
    {#snippet children(JobPart)}
      {#key shown}
        <JobPart
          bind:values
          {ws}
          {idIn}
          part={shown}
          {problems}
          disabled={busy || readonly}
          {ask}
          onfocused={() => (ask = undefined)}
          onremove={remove}
        />
      {/key}
    {/snippet}
  </Lazy>
{/snippet}

{#snippet addStep()}
  {#if !readonly}
    <button type="button" id="{id}-add" class="k-btn" disabled={busy} onclick={add} {@attach addShown}>
      <Icon name="plus" />{em.formAddTask()}
    </button>
  {/if}
{/snippet}

<div class="k-page jb-editor" bind:this={top}>
  {#if alone}
    <PageHead
      title={stepName}
      back={{
        href: page.url.pathname,
        label: title,
        onclick: (e) => {
          e.preventDefault();
          history.back();
        },
      }}
      bar
    >
      {#snippet actions()}
        <button type="button" class="k-btn k-btn--primary" onclick={() => history.back()}>{em.formDone()}</button>
      {/snippet}
    </PageHead>
  {:else}
    <PageHead {title} {lead} {help} {back} bar>
      {#snippet actions()}
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
        <a class="k-btn" href={cancel}>{em.cancelEdit()}</a>
        {#if !readonly}
          <button type="button" class="k-btn k-btn--primary" disabled={busy} onclick={submit}>
            {busy ? em.formSaving() : em.formSave()}
          </button>
        {/if}
      {/snippet}
    </PageHead>
  {/if}
  <!-- Once, for the steps and a step's own page: the read of `?file=` lives in it and must not start over or stop. -->
  {@render notes?.()}
  {#if alone}
    {@render part()}
  {:else}
    {#if general}<ErrorState {error} />{/if}
    {#if count > 0}
      <div class="k-callout k-callout--warn" role="alert">
        <p>{em.formProblems({ count })}</p>
        {#if problems["/definition/tasks"]}<p>{problems["/definition/tasks"]}</p>{/if}
        {#each unplaced as [pointer, problem] (pointer)}<p><span class="mono">{pointer}</span>: {problem}</p>{/each}
      </div>
    {/if}
    {#if values.tasks.length === 0}
      <Lazy load={empty}>
        {#snippet children(Empty)}
          <Empty title={em.formFirstTitle()} body={em.formFirstBody()} heading={2} actions={addStep} />
        {/snippet}
      </Lazy>
    {:else}
      <section class="jb-part" aria-labelledby="{id}-steps">
        <h2 id="{id}-steps">{em.formSteps()}</h2>
        {#if rows.current}
          <ul class="k-list" bind:this={list}>
            {#each nodes as node, i (i)}
              <ListRow
                icon={node.icon}
                {...node.tone ? { tone: node.tone } : {}}
                name={node.title}
                line={node.under}
                current={!phone.current && shown === i}
                onselect={() => open(i)}
              />
            {/each}
          </ul>
        {:else}
          <Lazy load={graph} loading={Loading}>
            {#snippet children(Graph)}
              <Graph
                {nodes}
                {edges}
                label={em.formSteps()}
                nodeHead={em.formStep()}
                quiet
                selected={String(shown)}
                onselect={(node) => open(Number(node))}
              />
            {/snippet}
          </Lazy>
        {/if}
        <div class="jb-add-step">{@render addStep()}</div>
      </section>
    {/if}
    {#if !phone.current}
      <ul class="k-list jb-settings-row">
        <ListRow
          icon={wrong.has("settings") ? "err" : "sliders"}
          {...wrong.has("settings") ? { tone: "err" as const } : {}}
          name={em.formSettings()}
          line={settingsLine}
          current={shown === "settings"}
          onselect={() => open("settings")}
        />
      </ul>
    {/if}
  {/if}
</div>

<LeaveGuard {changed} {saved} />
