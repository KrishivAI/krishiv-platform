<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A finished run's two ways to run again. Repair runs the tasks that did not succeed, in the same run, and the
     dialog lists them before it acts. Replay starts a new run at a chosen task and says which tasks run and which keep
     their results. Both read the job's definition when their dialog opens; the server decides in the end. A run that
     succeeded has something to repair only when the job has gained tasks since, so its job is read with the page.
     Replay is not shown until the server has its route (`served.ts`). -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as rm from "#lib/i18n/gen/jobs-rerun.ts";
  import { jobKeys } from "./keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { firstFailure, runStateView, type Attempt, type Run, type TaskDef } from "./model.ts";
  import { keepAnswer } from "./answer.ts";
  import { jobQuery } from "./one.ts";
  import { jobVersionQuery, repairTasks, replaySplit, type RepairTask } from "./rerun.ts";
  import { REPLAY_SERVED } from "./served.ts";

  let {
    ws,
    run,
    attempts,
    asked = $bindable(false),
    repairable = $bindable(false),
    onrepaired,
    onreplayed,
  }: {
    ws: string;
    run: Run;
    /** The run's attempts; `undefined` until they are read. */
    attempts: readonly Attempt[] | undefined;
    /** The page's Repair button was pressed. */
    asked?: boolean;
    /** Says whether the page has something to repair, so that it shows the button. */
    repairable?: boolean;
    onrepaired: (run: Run) => void;
    onreplayed: (run: Run) => void;
  } = $props();

  const id = $props.id();
  const client = useQueryClient();
  let open = $state<"repair" | "replay">();
  const ended = $derived(runStateView(run.state).state);
  const job = createQuery(() => ({
    ...jobQuery(ws, run.job_id),
    enabled: open !== undefined || ended === "succeeded",
  }));
  const current = $derived(job.data ?? undefined);
  // A repair with another version changes the run's version; `original` still runs the one it started with.
  const first = $derived(run.first_job_version ?? run.job_version);
  const choice = $derived(current !== undefined && current.current_version !== first);

  let version = $state<"current" | "original">("current");
  const wantsOriginal = $derived(open === "repair" && choice && version === "original");
  const original = createQuery(() => jobVersionQuery(ws, run.job_id, first ?? 0, wantsOriginal));
  const repairDefinition = $derived(wantsOriginal ? original.data?.definition : current?.definition);
  const repairs = $derived(repairDefinition && attempts ? repairTasks(repairDefinition.tasks, attempts) : undefined);
  const plan = $derived(repairDefinition && repairs ? repairPlan(repairDefinition.tasks, repairs) : []);
  /** What each step does in the repair, the ones that run first. */
  function repairPlan(tasks: readonly TaskDef[], runs: readonly RepairTask[]) {
    const again = new Set(runs.map((t) => t.key));
    const line = (t: RepairTask) =>
      (tasks.find((d) => d.key === t.key)?.after ?? []).some((k) => again.has(k))
        ? rm.repairAfter()
        : t.state
          ? rm.repairRuns()
          : rm.repairNeverRan();
    return [
      ...runs.map((t) => ({ key: t.key, runs: true, line: line(t) })),
      ...tasks.filter((t) => !again.has(t.key)).map((t) => ({ key: t.key, runs: false, line: rm.repairKeeps() })),
    ];
  }
  const canRepair = $derived.by(() => {
    if (ended === "skipped") return false;
    if (ended !== "succeeded") return true;
    return choice && !!current && !!attempts && repairTasks(current.definition.tasks, attempts).length > 0;
  });

  $effect(() => {
    repairable = canRepair;
  });
  $effect(() => {
    if (!asked) return;
    asked = false;
    show("repair");
  });

  let picked = $state<string>();
  const tasks = $derived(current?.definition.tasks ?? []);
  const from = $derived.by(() => {
    if (picked !== undefined && tasks.some((t) => t.key === picked)) return picked;
    const failed = firstFailure(attempts ?? [])?.task_key;
    return tasks.find((t) => t.key === failed)?.key ?? tasks[0]?.key ?? "";
  });
  const split = $derived(replaySplit(tasks, from));

  // What one confirmed dialog sends and where its answer goes: the page may show another run by the time it comes.
  type Sent<B> = { ws: string; run: string; job: string; body: B };
  type RepairBody = { version: "current" | "original"; accept_unfinished?: true };
  // The pass is part of the key: a repair that did start, with its answer lost, must not answer for the next one.
  type SentRepair = Sent<RepairBody> & { pass: number };
  const sent = <B,>(body: B): Sent<B> => ({ ws, run: run.id, job: run.job_id, body });
  const stale = (done: Run, s: Sent<unknown>) => {
    void client.invalidateQueries({ queryKey: jobKeys.runTasks(s.ws, done.id) });
    void client.invalidateQueries({ queryKey: jobKeys.jobRuns(s.ws, s.job) });
    void client.invalidateQueries({ queryKey: jobKeys.jobs(s.ws) });
  };
  const here = (s: Sent<unknown>) => s.ws === ws && s.run === run.id;
  const repairKey = retryKey();
  const replayKey = retryKey();
  // Set once the server refused because an earlier statement may still run; it stays through the next try.
  let unfinished = $state(false);
  let accept = $state(false);
  const repair = createMutation(() => ({
    mutationFn: async (s: SentRepair) =>
      body(
        await api.POST("/api/v1/w/{ws}/runs/{run}:repair", {
          params: { path: { ws: s.ws, run: s.run } },
          body: s.body,
          headers: repairKey.headers(s),
        }),
      ),
    onSuccess: (done: Run, s: SentRepair) => {
      repairKey.done();
      void keepAnswer(client, jobKeys.run(s.ws, s.run), done);
      stale(done, s);
      if (!here(s)) return;
      open = undefined;
      onrepaired(done);
    },
    onError: (error: Error, s: SentRepair) => {
      if (here(s) && error instanceof ApiError && error.errorClass === "KRISHIV_JOB_SESSION_OPEN") unfinished = true;
    },
  }));
  const replay = createMutation(() => ({
    mutationFn: async (s: Sent<{ from_task: string }>) =>
      body(
        await api.POST("/api/v1/w/{ws}/runs/{run}:replay", {
          params: { path: { ws: s.ws, run: s.run } },
          body: s.body,
          headers: replayKey.headers(s),
        }),
      ),
    onSuccess: (done: Run, s: Sent<{ from_task: string }>) => {
      replayKey.done();
      stale(done, s);
      if (!here(s)) return;
      open = undefined;
      onreplayed(done);
    },
  }));

  function show(which: "repair" | "replay") {
    repair.reset();
    replay.reset();
    version = "current";
    unfinished = false;
    accept = false;
    picked = undefined;
    open = which;
    // The job may have a newer version than the one read for an earlier dialog.
    if (job.data) void job.refetch();
  }
</script>

{#if REPLAY_SERVED}
  <button class="k-btn" onclick={() => show("replay")}>{rm.replayRun()}</button>
{/if}

<!-- A closed dialog keeps its children, so each one draws its own only while open: a hidden skeleton would count its
     seconds from the page load. -->
<Confirm
  bind:open={() => open === "repair", (on) => (open = on ? "repair" : undefined)}
  title={rm.repairTitle()}
  action={m.repairRun()}
  busy={repair.isPending || job.isError || (wantsOriginal && original.isError) || !repairs || repairs.length === 0}
  onconfirm={() =>
    repair.mutate({
      ...sent({ version: choice ? version : "current", ...(accept ? { accept_unfinished: true as const } : {}) }),
      pass: run.repair_pass,
    })}
>
  {#if open === "repair"}
    {#if isNotServed(job.error)}
      <p>{rm.rerunJobDeleted()}</p>
    {:else if job.isError}
      <ErrorState error={job.error} onRetry={() => job.refetch()} />
    {:else if !current || !attempts}
      <Loading lines={3} />
    {:else}
      {#if choice}
        <fieldset class="k-field jb-rerun-from">
          <legend class="k-label">{rm.repairVersionLegend()}</legend>
          <div class="c-radios">
            <label class="k-check">
              <input type="radio" name="{id}-version" value="current" bind:group={version} />
              {rm.repairVersionCurrent({ n: current.current_version })}
            </label>
            <label class="k-check">
              <input type="radio" name="{id}-version" value="original" bind:group={version} />
              {rm.repairVersionOriginal({ n: first ?? 0 })}
            </label>
          </div>
        </fieldset>
      {/if}
      {#if wantsOriginal && original.isError}
        <ErrorState error={original.error} onRetry={() => original.refetch()} />
      {:else if wantsOriginal && original.data === null}
        <p>{rm.repairVersionGone({ n: first ?? 0 })}</p>
      {:else if !repairs}
        <Loading lines={2} />
      {:else if repairs.length === 0}
        <p>{rm.repairNothing()}</p>
      {:else}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="jb-rerun" tabindex="0" role="region" aria-label={m.stepsTitle()}>
          <ul class="k-list">
            {#each plan as one (one.key)}
              <ListRow icon={one.runs ? "refresh" : "check"} name={one.key} line={one.line} />
            {/each}
          </ul>
        </div>
      {/if}
    {/if}
    {#if repair.isError}<ErrorState error={repair.error} title={rm.repairFailed()} />{/if}
    {#if unfinished}
      <label class="k-check"><input type="checkbox" bind:checked={accept} /> {rm.repairAccept()}</label>
    {/if}
  {/if}
</Confirm>

<Confirm
  bind:open={() => open === "replay", (on) => (open = on ? "replay" : undefined)}
  title={rm.replayTitle({ run: run.id })}
  action={rm.replayAction()}
  busy={replay.isPending || job.isError || !current || !attempts || split.runs.length === 0}
  onconfirm={() => replay.mutate(sent({ from_task: from }))}
>
  {#if open === "replay"}
    {#if isNotServed(job.error)}
      <p>{rm.rerunJobDeleted()}</p>
    {:else if job.isError}
      <ErrorState error={job.error} onRetry={() => job.refetch()} />
    {:else if !current || !attempts}
      <Loading lines={3} />
    {:else}
      <p>{rm.replayBody({ n: current.current_version })}</p>
      <div class="k-field">
        <label for="{id}-from">{rm.replayFrom()}</label>
        <span class="k-select-wrap">
          <select id="{id}-from" class="k-select" bind:value={() => from, (key) => (picked = key)}>
            {#each tasks as t (t.key)}<option value={t.key}>{t.key}</option>{/each}
          </select>
          <Icon name="cd" />
        </span>
      </div>
      <dl class="jb-params" aria-live="polite">
        {#each [[rm.replayRuns(), split.runs], [rm.replayKeeps(), split.keeps], [rm.replayRest(), split.rest]] as const as [word, list] (word)}
          {#if list.length > 0}
            <dt>{word}</dt>
            <dd>
              {#each list as key, i (key)}{i > 0 ? ", " : ""}<code>{key}</code>{/each}
            </dd>
          {/if}
        {/each}
      </dl>
    {/if}
    {#if replay.isError}<ErrorState error={replay.error} title={rm.replayFailed()} />{/if}
  {/if}
</Confirm>
