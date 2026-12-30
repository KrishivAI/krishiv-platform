<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The middle of a job's page: what broke its last run, its steps with how they went in that run, and its runs, as
     bars as high as they took long and as a list. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as run from "#lib/i18n/gen/jobs-run.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { failureLineQuery } from "#lib/jobs/log.ts";
  import {
    attemptStateView,
    firstFailure,
    recentLabel,
    runStateView,
    runTook,
    triggerKindText,
    type Attempt,
    type Job,
    type Run,
  } from "#lib/jobs/model.ts";
  import { runTasksQuery } from "#lib/jobs/queries.ts";
  import { runTasks } from "#lib/jobs/run-tasks.ts";
  import { runGraph, runViewSearch } from "#lib/jobs/run-view.ts";
  import { atText, dateText, longText, nameText } from "#lib/jobs/when.ts";
  import { LIVE_POLL_MS } from "#lib/queries/live.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Graph from "#lib/ui/flow/Graph.svelte";
  import type { GraphNode } from "#lib/ui/flow/graph.ts";
  import type { State } from "#lib/ui/flow/state.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import type { IconName } from "#lib/ui/icons.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { px } from "#lib/sql/cssom.ts";

  let {
    ws,
    job,
    runs,
    now,
    more,
  }: {
    ws: string;
    job: Job;
    /** Newest first. */
    runs: readonly Run[];
    now: number;
    /** Reads the next page, while there is one. */
    more: { busy: boolean; read: () => void } | undefined;
  } = $props();

  /** How many runs the bars show, and the list before "Show more". */
  const BARS = 14;
  const FIRST = 5;
  const HEIGHT = 64;
  const loc = $derived(locale());
  const phone = new MediaQuery("(max-width: 767px)", false);
  const href = (run: string) => resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: job.id, run });

  const last = $derived(runs[0]);
  const lastView = $derived(last && runStateView(last.state));
  const attempts = createQuery(() => ({
    ...runTasksQuery(ws, last?.id ?? ""),
    enabled: last !== undefined,
    // Again until no attempt is left open in what was read, as the run may end between two reads.
    refetchInterval: (q: { state: { data?: Attempt[] | undefined } }) =>
      lastView?.busy || q.state.data?.some((a) => attemptStateView(a.state).busy) ? LIVE_POLL_MS : (false as const),
  }));

  const broke = $derived(lastView?.tone === "err" ? firstFailure(attempts.data ?? []) : undefined);
  const line = createQuery(() =>
    failureLineQuery(
      last && broke?.started_at
        ? { ws, run: last.id, task: broke.task_key, pass: broke.repair_pass, attempt: broke.attempt }
        : undefined,
    ),
  );

  const took = (a: Attempt) => {
    const from = Date.parse(a.started_at ?? "");
    const to = Date.parse(a.ended_at ?? "");
    return Number.isFinite(from) && Number.isFinite(to) ? longText(Math.max(0, to - from), loc) : undefined;
  };
  /** The steps, with how each went once the last run's are read. One that went well says how long it took. */
  const steps = $derived.by(() => {
    const read = last && attempts.data;
    const { nodes, edges } = runGraph(job.definition.tasks, read ? runTasks(read) : [], !lastView?.busy, took);
    return {
      edges,
      nodes: nodes.map((n): GraphNode => {
        if (!read) return { id: n.id, title: n.title };
        const { under, ...rest } = n;
        // A step kept back by a failed one did not go wrong itself: the page says so quietly.
        const state =
          n.state?.tone === "ok" && under
            ? { ...n.state, word: under }
            : n.state?.tone === "warn" && !n.state.busy
              ? { word: run.taskDidNotRun(), tone: "plain" as const }
              : n.state;
        return { ...rest, state, href: href(last.id) + runViewSearch({ task: n.id }) };
      }),
    };
  });

  function icon(state: State | undefined): { icon: IconName; tone?: "err" | "warn" } {
    if (state?.tone === "err") return { icon: "err", tone: "err" };
    if (state?.tone === "warn") return { icon: "warn", tone: "warn" };
    return { icon: state?.tone === "ok" ? "check" : "jobs" };
  }

  const bars = $derived(runs.slice(0, BARS).toReversed());
  const longest = $derived(Math.max(1, ...bars.map((r) => runTook(r, now) ?? 0)));
  const high = (r: Run) => Math.max(6, Math.round(((runTook(r, now) ?? 0) / longest) * HEIGHT));
  const day = (r: Run | undefined) => {
    const at = Date.parse(r?.queued_at ?? "");
    return Number.isFinite(at) ? dateText(at, now, loc) : "";
  };

  let all = $state(false);
  const listed = $derived(all ? runs : runs.slice(0, FIRST));
  /** "46 seconds", "Failed after 15 seconds", "Running"; who started it, when it was not the schedule. */
  function runLine(r: Run): string {
    const v = runStateView(r.state);
    const ms = runTook(r, now);
    const time = ms === undefined || v.busy ? undefined : longText(ms, loc);
    const went = time === undefined ? v.word : v.tone === "ok" ? time : m.endedAfter({ state: v.word, took: time });
    return r.trigger_kind === "cron" ? went : `${went} · ${triggerKindText(r.trigger_kind)}`;
  }
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- `href` resolves it -->
{#if last && lastView?.tone === "err"}
  <section class="k-error" aria-labelledby="jb-broke">
    <Icon name="err" />
    <h2 id="jb-broke" class="jb-broke">
      {line.data?.text ?? (broke ? m.stepFailed({ task: broke.task_key }) : m.runTitleFailed())}
    </h2>
    <p>
      {broke
        ? m.failedInStep({ time: atText(last.queued_at, now, loc), task: broke.task_key })
        : m.failedAt({ state: lastView.word, time: atText(last.queued_at, now, loc) })}
    </p>
    <div class="acts"><a class="k-btn" href={href(last.id)}>{m.seeRun()}</a></div>
  </section>
{/if}

<section class="jb-part" aria-labelledby="jb-steps">
  <h2 id="jb-steps">{m.stepsTitle()}</h2>
  {#if attempts.isError}<ErrorState read error={attempts.error} onRetry={() => attempts.refetch()} />{/if}
  {#if phone.current}
    <ul class="k-list">
      {#each steps.nodes as n (n.id)}
        <ListRow {...icon(n.state)} name={n.title} href={n.href} line={n.state?.word} />
      {/each}
    </ul>
  {:else}
    <Graph nodes={steps.nodes} edges={steps.edges} label={m.tasksLabel()} nodeHead={m.colTask()} quiet />
  {/if}
</section>

<section class="jb-part" aria-labelledby="jb-runs">
  <h2 id="jb-runs">{m.tabRuns()}</h2>
  {#if runs.length === 0}
    <Empty title={m.noRunsTitle()} body={m.noRunsBody()} icon="jobs" />
  {:else}
    {#if bars.length > 1}
      <div class="jb-took">
        <p class="sr-only">{recentLabel(runs.slice(0, BARS))}</p>
        <div class="jb-took-bars" aria-hidden="true">
          {#each bars as r (r.id)}
            {@const v = runStateView(r.state)}
            <span
              class={["jb-took-bar", v.tone === "err" && "jb-bar--err", v.busy && "jb-bar--busy"]}
              title={`${nameText(r.queued_at, now, loc)}: ${runLine(r)}`}
              {@attach px("height", high(r))}
            ></span>
          {/each}
        </div>
        <p class="jb-took-days" aria-hidden="true"><span>{day(bars[0])}</span><span>{day(bars.at(-1))}</span></p>
      </div>
    {/if}
    <ul class="k-list" aria-label={m.runsLabel()}>
      {#each listed as r (r.id)}
        <ListRow
          {...icon(runStateView(r.state))}
          name={nameText(r.queued_at, now, loc) || r.id}
          href={href(r.id)}
          line={runLine(r)}
        />
      {/each}
    </ul>
    {#if listed.length < runs.length || more}
      <div class="jb-more">
        <button
          class="k-btn k-btn--sm"
          disabled={more?.busy}
          onclick={() => {
            if (all) more?.read();
            else all = true;
          }}
        >
          {m.showMore()}
        </button>
      </div>
    {/if}
  {/if}
</section>
