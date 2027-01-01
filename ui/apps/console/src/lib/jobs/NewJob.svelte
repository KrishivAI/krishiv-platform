<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New" on the Jobs page, `?new=job`: what should run. A query is asked for in a second window (`?new=query`) and
     saved with `POST …/jobs` as a job of one step; several steps and a pipeline have pages of their own. -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { beforeNavigate, goto, type BeforeNavigate } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import * as m from "#lib/i18n/gen/jobs-new.ts";
  import { newJobCompute } from "#lib/computes/only.ts";
  import { addressOf, usableComputesNow } from "#lib/computes/at-save.ts";
  import { savingTo } from "#lib/computes/saving.ts";
  import { samePerson } from "#lib/person.ts";
  import { leavesSession } from "#lib/session-over.ts";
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

  // What is typed stays between the two windows. Closing them, or going elsewhere, asks first; also while it is saved,
  // which can fail. The browser closes a window at Escape by itself: it opens again for someone who stays.
  const typed = $derived(JSON.stringify(values) !== JSON.stringify(empty()));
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
  $effect(() => void idIn(ws).catch(() => undefined)); // The save asks again.
  onDestroy(() => (left = true));
  const create = createMutation(() => ({
    // `to` is the workspace of the click: another one may be open once the computes are read.
    mutationFn: async (to: string) => {
      const sent = $state.snapshot(values);
      const id = await idIn(to);
      if (sent.compute === "") sent.compute = newJobCompute(await usableComputesNow(client, to, id));
      await same();
      const job = body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws: id } },
          body: { name: sent.name.trim(), definition: definitionOf(sent) },
        }),
      );
      return { job, at: await addressOf(to, id) };
    },
    onSuccess: async ({ job, at }, to) => {
      await client.invalidateQueries({ queryKey: jobKeys.jobs(to) });
      if (left) return;
      if (view !== "query" || to !== page.params.ws) {
        // Saved: the window starts empty the next time, so that the same job is not made twice.
        values = empty();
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
  const problems = $derived<Problems>({ ...(tried ? check(values) : {}), ...server });
  const under = (pointer: string) =>
    Object.entries(problems).find(([k]) => k === pointer || k.startsWith(`${pointer}/`))?.[1];
  const query = $derived(tried && !task?.statements[0]?.trim() ? m.problemQuery() : under(`${STEP}/statements`));
  const general = $derived(create.isError && Object.keys(server).length === 0);
  const unplaced = $derived(unclaimed(problems, values));

  function send() {
    tried = true;
    if (Object.keys(check(values)).length === 0) create.mutate(ws);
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
        <div class="k-field" class:k-field--error={query}>
          <label for="{id}-q">{m.queryField()}</label>
          <textarea
            id="{id}-q"
            class="k-textarea mono"
            rows="5"
            spellcheck="false"
            bind:value={task.statements[0]}
            aria-invalid={query ? "true" : undefined}
            aria-describedby={query ? `${id}-q-e ${id}-q-h` : `${id}-q-h`}></textarea>
          <p class="help" id="{id}-q-h">{m.queryRows()}</p>
          {#if query}<p class="k-field-msg" id="{id}-q-e">{query}</p>{/if}
        </div>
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
        <div class="jb-when">
          <ScheduleFields
            {ws}
            id="{id}-g"
            {trigger}
            {zones}
            overlaps={false}
            problem={problems["/definition/triggers/0/expression"]}
            zoneProblem={problems["/definition/triggers/0/time_zone"]}
            onchange={(change) => Object.assign(trigger, change)}
          />
        </div>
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
