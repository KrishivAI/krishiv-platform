<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A job's last runs by task: which task failed in which run. A cell opens that run at that task, with its log. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQueries } from "@tanstack/svelte-query";
  import * as t from "#lib/i18n/gen/jobs-run.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { attemptStateView, runStateView, type Attempt, type Run } from "#lib/jobs/model.ts";
  import { runTasksQuery } from "#lib/jobs/queries.ts";
  import { GRID_RUNS, gridCells, gridTasks, runViewSearch } from "#lib/jobs/run-view.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import RunGrid from "#lib/ui/flow/RunGrid.svelte";

  let {
    ws,
    job,
    tasks,
    all,
    now,
  }: {
    ws: string;
    /** The job's id. */
    job: string;
    /** The tasks of the job's version now, in its order. */
    tasks: readonly string[];
    /** The runs that were read, newest first. Only the last ones show. */
    all: readonly Run[];
    now: number;
  } = $props();

  const runs = $derived(all.slice(0, GRID_RUNS));

  // Read again while the run goes on, and after its end until no attempt is left open in what was read.
  const reads = createQueries(() => ({
    queries: runs.map((r) => ({
      ...runTasksQuery(ws, r.id, r),
      refetchInterval: (query: { state: { data?: Attempt[] | undefined } }) =>
        runStateView(r.state).busy || query.state.data?.some((a) => attemptStateView(a.state).busy)
          ? LIVE_POLL_MS
          : (false as const),
    })),
  }));
  const failed = $derived(reads.filter((r) => r.isError));
  // A run shows once its tasks are read: before that, "not in this run" would not be true.
  const read = $derived(
    runs.flatMap((run, i) => {
      const attempts = reads[i]?.data;
      return attempts ? [{ run, cells: gridCells(attempts) }] : [];
    }),
  );
  const cells = $derived(new Map(read.map((r) => [r.run.id, r.cells])));
  const times = $derived(read.map((r) => r.run.queued_at));
  const href = (run: string) => resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job, run });
</script>

<section class="jb-lately" aria-labelledby="jb-grid-title">
  <h2 id="jb-grid-title">{t.gridTitle()}</h2>
  {#if failed.length > 0}
    <ErrorState read error={failed[0]?.error} onRetry={() => failed.forEach((r) => void r.refetch())} />
  {:else if read.length === 0}
    <Loading lines={3} />
  {/if}
  <!-- The runs that could be read stay beside the error. -->
  {#if read.length > 0}
    <RunGrid
      runs={read.map(({ run }) => ({
        id: run.id,
        title: run.queued_at ? nameText(run.queued_at, now, locale(), times) : run.id,
        state: runStateView(run.state),
        href: href(run.id),
      }))}
      tasks={gridTasks(
        tasks,
        read.map((r) => r.cells),
      )}
      cell={(run, task) => {
        const state = cells.get(run.id)?.get(task.id);
        return state && { state, href: href(run.id) + runViewSearch({ task: task.id }) };
      }}
      label={t.gridLabel()}
      runHead={m.colRun()}
    />
  {/if}
</section>
