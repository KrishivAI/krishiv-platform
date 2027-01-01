<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Backfill: one run of the job for each hour, day or week of past dates. The dialog asks the server what would
     start (`dry_run`) for every change and says it before anything runs; its button carries the number of runs. Not
     shown until the server has the route (`served.ts`). -->
<script lang="ts">
  import { untrack } from "svelte";
  import { createMutation, createQuery, keepPreviousData, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/jobs-backfill.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    appendingTasks,
    askOf,
    lastWeek,
    MAX_AT_ONCE,
    planQuery,
    problemsOf,
    stepText,
    zoneOf,
    type Ask,
    type Every,
  } from "./backfill.ts";
  import { aboutText } from "./about.ts";
  import { jobKeys } from "./keys.ts";
  import type { Job } from "./model.ts";

  let {
    open = $bindable(false),
    ws,
    job,
    onstarted,
  }: {
    /** Set to open the dialog; each opening starts with fresh fields. */
    open?: boolean;
    ws: string;
    job: Job;
    onstarted: (runs: number) => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const loc = $derived(locale());
  const zone = $derived(zoneOf(job));
  const appends = $derived(appendingTasks(job));

  let from = $state("");
  let to = $state("");
  let every = $state<Every>("day");
  let atOnce = $state<number | null>(2);
  let skip = $state(true);
  const typed = $derived({ from, to, every, atOnce, skip });
  const problems = $derived(problemsOf(typed));
  const ask = $derived(askOf(typed, zone));

  // The plan is asked once the typing pauses; until then the button waits, so it never starts another range than the
  // one its number is about.
  let asked = $state.raw<Ask | undefined>();
  $effect(() => {
    const next = ask;
    const timer = setTimeout(() => (asked = next), 300);
    return () => clearTimeout(timer);
  });
  const plan = createQuery(() => ({
    ...planQuery(ws, job.id, asked, open),
    placeholderData: keepPreviousData,
  }));
  const settled = $derived(
    ask !== undefined && JSON.stringify(ask) === JSON.stringify(asked) && !plan.isPlaceholderData && !plan.isFetching,
  );
  const p = $derived(ask ? plan.data : undefined);
  // A refused range (too many runs, for one) is about the fields, so it is said under them.
  const refused = $derived(
    ask && plan.error instanceof ApiError && plan.error.status === 400 ? plan.error.message : undefined,
  );
  const datesProblem = $derived(
    problems.dates === "missing"
      ? m.backfillDatesMissing()
      : problems.dates === "order"
        ? m.backfillDatesOrder()
        : refused,
  );
  const doneDays = $derived.by(() => {
    const starts = p?.succeeded_step_starts ?? [];
    if (starts.length === 0 || starts.length > 5 || starts.length !== p?.succeeded_steps) return undefined;
    return new Intl.ListFormat(loc, { type: "unit" }).format(
      starts.map((s) => stepText(s, every === "hour" ? "1h" : "1d", zone, loc)),
    );
  });

  type Sent = { ws: string; job: string; ask: Ask; runs: number };
  const startKey = retryKey();
  const start = createMutation(() => ({
    mutationFn: async (s: Sent) =>
      body(
        await api.POST("/api/v1/w/{ws}/jobs/{job}:backfill", {
          params: { path: { ws: s.ws, job: s.job } },
          body: { ...s.ask, dry_run: false },
          headers: startKey.headers([s.ws, s.job, s.ask]),
        }),
      ),
    onSuccess: (_: unknown, s: Sent) => {
      startKey.done();
      void client.invalidateQueries({ queryKey: jobKeys.backfills(s.ws, s.job) });
      void client.invalidateQueries({ queryKey: jobKeys.jobRuns(s.ws, s.job) });
      void client.invalidateQueries({ queryKey: jobKeys.jobs(s.ws) });
      if (s.ws !== ws || s.job !== job.id) return;
      open = false;
      onstarted(s.runs);
    },
  }));

  function fresh() {
    start.reset();
    ({ from, to } = lastWeek(Date.now(), zone));
    every = "day";
    atOnce = 2;
    skip = true;
  }
  $effect.pre(() => {
    if (open) untrack(fresh);
  });
</script>

<Confirm
  bind:open
  title={m.backfillTitle({ job: job.name })}
  action={p && p.runs > 0 ? m.backfillAction({ count: p.runs }) : m.backfill()}
  busy={start.isPending || !settled || plan.isError || !p || p.runs === 0}
  onconfirm={() => ask && p && start.mutate({ ws, job: job.id, ask, runs: p.runs })}
>
  {#if open}
    <p>{m.backfillBody()}</p>
    <div class="jb-dates">
      <div class="k-field" class:k-field--error={datesProblem !== undefined}>
        <label for="{id}-from">{m.backfillFrom()}</label>
        <input
          id="{id}-from"
          class="k-input"
          type="date"
          bind:value={from}
          aria-invalid={datesProblem !== undefined}
          aria-describedby="{id}-zone {id}-dates"
        />
      </div>
      <div class="k-field" class:k-field--error={datesProblem !== undefined}>
        <label for="{id}-to">{m.backfillTo()}</label>
        <input
          id="{id}-to"
          class="k-input"
          type="date"
          bind:value={to}
          aria-invalid={datesProblem !== undefined}
          aria-describedby="{id}-zone {id}-dates"
        />
      </div>
    </div>
    <div>
      <p id="{id}-zone" class="jb-quiet">{m.backfillZone({ zone })}</p>
      <div id="{id}-dates" role="alert">
        {#if datesProblem !== undefined}<span class="k-field-msg">{datesProblem}</span>{/if}
      </div>
    </div>
    <div class="jb-dates">
      <div class="k-field">
        <label for="{id}-every">{m.backfillEvery()}</label>
        <span class="k-select-wrap">
          <select id="{id}-every" class="k-select" bind:value={every}>
            <option value="hour">{m.everyHour()}</option>
            <option value="day">{m.everyDay()}</option>
            <option value="week">{m.everyWeek()}</option>
          </select>
          <Icon name="cd" />
        </span>
      </div>
      <div class="k-field" class:k-field--error={problems.atOnce}>
        <label for="{id}-once">{m.backfillAtOnce()}</label>
        <input
          id="{id}-once"
          class="k-input"
          type="number"
          min="1"
          max={MAX_AT_ONCE}
          bind:value={atOnce}
          aria-invalid={problems.atOnce === true}
          aria-describedby={problems.atOnce ? `${id}-once-msg` : undefined}
        />
        {#if problems.atOnce}
          <span id="{id}-once-msg" class="k-field-msg" role="alert">{m.backfillAtOnceRange({ max: MAX_AT_ONCE })}</span>
        {/if}
      </div>
    </div>

    {#if ask && refused === undefined}
      {#if plan.isError}
        <ErrorState error={plan.error} onRetry={() => plan.refetch()} />
      {:else if !p}
        <Loading lines={2} />
      {:else}
        {#if p.succeeded_steps > 0}
          <label class="k-check">
            <input type="checkbox" bind:checked={skip} />
            <span>
              {m.backfillSkip({ count: p.succeeded_steps })}
              {#if doneDays}<span class="jb-quiet">{doneDays}</span>{/if}
            </span>
          </label>
        {/if}
        <div class="jb-plan" aria-live="polite" aria-busy={!settled}>
          <p>
            <strong>{p.runs === 0 ? m.backfillNothing() : m.backfillRuns({ count: p.runs })}</strong>
            {#if p.runs > 0}
              {p.estimate ? aboutText(p.estimate.duration_seconds * 1000, "takes") : m.backfillNoEstimate()}
            {/if}
          </p>
          {#if p.steps_without_fire}<p class="jb-quiet">
              {m.backfillOffSchedule({ count: p.steps_without_fire })}
            </p>{/if}
          {#if p.fire_match === "skipped_too_many_fires"}<p class="jb-quiet">{m.backfillOnlyBackfills()}</p>{/if}
        </div>
      {/if}
    {/if}
    {#if appends.length > 0}
      <p class="k-callout k-callout--warn">
        <Icon name="warn" />
        <span>{m.backfillAppends({ tasks: new Intl.ListFormat(loc).format(appends) })}</span>
      </p>
    {/if}
    <p class="jb-quiet">{m.backfillBehind()}</p>
    {#if start.isError}<ErrorState error={start.error} title={m.backfillFailed()} />{/if}
  {/if}
</Confirm>
