<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The form of a pipeline's triggers. The server keeps them as one list, so they are saved together. A kind of trigger
     that this console does not know is sent back as it came. -->
<script lang="ts">
  import { type Snippet, tick, untrack } from "svelte";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/pipelines-flow.ts";
  import { emptyTrigger } from "#lib/jobs/form.ts";
  import "#lib/jobs/jobs.css";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { zoneChoices, zoneName } from "#lib/zones.ts";
  import { setTriggers, triggersQuery } from "./queries.ts";
  import {
    type Draft,
    draftOf,
    LAG_UNITS,
    lagAllowed,
    lagSeconds,
    type LagUnit,
    MAX_PIPELINE_TRIGGERS,
    problemAt,
    triggerOf,
    type TriggerState,
  } from "./triggers.ts";

  let {
    ws,
    pipeline,
    triggers,
    status,
  }: {
    ws: string;
    pipeline: string;
    triggers: readonly TriggerState[];
    /** When a saved trigger starts next and what is wrong with it. */
    status: Snippet<[TriggerState, boolean?]>;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  const scheduleFields = () => import("#lib/jobs/ScheduleFields.svelte");
  const UNIT_TEXT: Record<LagUnit, () => string> = {
    day: m.unitDay,
    hour: m.unitHour,
    minute: m.unitMinute,
    second: m.unitSecond,
  };
  const here = zoneName(Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC");

  const textOf = (draft: Draft) => JSON.stringify(triggerOf(draft));
  const listText = (list: readonly Draft[]) => list.map(textOf).join();
  // Not taken from the query again while the form is open: a refresh would undo what was typed.
  const first = untrack(() => triggers.map((t) => draftOf(t.trigger)));
  let drafts = $state(first);
  let saved = $state(listText(first));
  let checked = $state(false);

  const changed = $derived(listText(drafts) !== saved);
  const states = $derived(new Map(triggers.map((t) => [textOf(draftOf(t.trigger)), t])));
  const zones = $derived(
    zoneChoices(
      Intl.supportedValuesOf("timeZone"),
      drafts.flatMap((d) => (d.kind === "cron" ? [d.values.timeZone] : [])),
    ),
  );
  const full = $derived(drafts.length >= MAX_PIPELINE_TRIGGERS);
  const lagWrong = (d: Draft) => d.kind === "target_lag" && !lagAllowed(lagSeconds(d.amount, d.unit));

  const save = createMutation(() => ({
    mutationFn: (at: { ws: string; pipeline: string; list: Draft[] }) =>
      setTriggers(at.ws, at.pipeline, at.list.map(triggerOf)),
    onSuccess: (now, at) => {
      client.setQueryData(triggersQuery(at.ws, at.pipeline).queryKey, now);
      const kept = now.triggers.map((t) => draftOf(t.trigger));
      // New drafts would draw every field again and lose the focus, so they are taken only when the server changed one.
      if (listText(kept) !== listText(at.list)) drafts = kept;
      saved = listText(kept);
      checked = false;
    },
  }));
  const details = $derived(save.error instanceof ApiError ? save.error.body?.details : undefined);

  async function submit(event: SubmitEvent) {
    event.preventDefault();
    if (!changed || save.isPending) return;
    checked = true;
    const wrong = drafts.findIndex(lagWrong);
    if (wrong < 0) return save.mutate({ ws, pipeline, list: $state.snapshot(drafts) as Draft[] });
    await tick();
    document.getElementById(`${uid}-${wrong}`)?.focus();
  }
  function add(draft: Draft) {
    save.reset();
    drafts.push(draft);
  }
  async function remove(i: number) {
    // The server's problems name triggers by their place, which changes here.
    save.reset();
    drafts.splice(i, 1);
    await tick();
    document.getElementById(`${uid}-add`)?.focus();
  }
</script>

{#snippet head(i: number, title: string, removeLabel: string)}
  <div class="jb-task-head">
    <h2 id="{uid}-{i}-legend">{title}</h2>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm" disabled={save.isPending} onclick={() => void remove(i)}>
      {removeLabel}
    </button>
  </div>
{/snippet}

<form class="jb-form stack" aria-label={m.schedule()} novalidate onsubmit={(event) => void submit(event)}>
  {#if drafts.length === 0}<p>{m.scheduleNone()}</p>{/if}
  {#each drafts as draft, i (draft)}
    {@const state = states.get(textOf(draft))}
    <fieldset class="jb-form-task stack" aria-labelledby="{uid}-{i}-legend">
      {#if draft.kind === "cron"}
        {@render head(i, m.schedule(), m.removeSchedule({ number: i + 1 }))}
        <Lazy load={scheduleFields} loading={Loading}>
          {#snippet children(ScheduleFields)}
            <ScheduleFields
              {ws}
              id="{uid}-{i}"
              trigger={draft.values}
              {zones}
              overlaps={false}
              problem={problemAt(details, i, "expression") ?? problemAt(details, i)}
              zoneProblem={problemAt(details, i, "time_zone")}
              onchange={(change) => Object.assign(draft.values, change)}
            />
          {/snippet}
        </Lazy>
      {:else if draft.kind === "target_lag"}
        {@render head(i, m.targetLag(), m.removeTargetLag())}
        <div class="ps-lag">
          <Field
            label={m.targetLag()}
            id="{uid}-{i}"
            hint={m.targetLagHelp()}
            error={checked && lagWrong(draft)
              ? m.lagWrong()
              : (problemAt(details, i, "seconds") ?? problemAt(details, i))}
          >
            {#snippet control(at)}
              <input {...at} class="k-input" inputmode="numeric" autocomplete="off" bind:value={draft.amount} />
            {/snippet}
          </Field>
          <Field label={m.lagUnit()} id="{uid}-{i}-unit">
            {#snippet control(at)}
              <span class="k-select-wrap">
                <select {...at} class="k-select" bind:value={draft.unit}>
                  {#each Object.keys(LAG_UNITS) as LagUnit[] as unit (unit)}
                    <option value={unit}>{UNIT_TEXT[unit]()}</option>
                  {/each}
                </select>
                <Icon name="cd" small />
              </span>
            {/snippet}
          </Field>
        </div>
      {:else}
        {@render head(i, m.schedule(), m.removeOther({ number: i + 1 }))}
        <p>{m.otherTrigger({ kind: draft.trigger.kind })}</p>
      {/if}
      {#if state}{@render status(state, draft.kind !== "cron")}{/if}
    </fieldset>
  {/each}

  <div class="ps-row">
    <button
      id="{uid}-add"
      type="button"
      class="k-btn"
      disabled={full || save.isPending}
      onclick={() => add({ kind: "cron", values: emptyTrigger(here) })}
    >
      {m.addSchedule()}
    </button>
    {#if !drafts.some((d) => d.kind === "target_lag")}
      <button
        type="button"
        class="k-btn"
        disabled={full || save.isPending}
        onclick={() => add({ kind: "target_lag", amount: "1", unit: "hour" })}
      >
        {m.addTargetLag()}
      </button>
    {/if}
  </div>

  {#if save.isError}<ErrorState error={save.error} />{/if}
  <div class="ps-row">
    <button class="k-btn k-btn--primary" disabled={!changed || save.isPending}>{m.save()}</button>
    <span role="status">{save.isSuccess && !changed ? m.saved() : ""}</span>
  </div>
</form>

<style>
  .ps-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-3);
  }
  .ps-lag {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, 200px), 1fr));
    gap: var(--space-4);
    align-items: start;
  }
</style>
