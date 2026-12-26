<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A run's tasks: the list, what broke first, and beside it the chosen task's attempts, errors, times and queries. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { attemptStateView, type Attempt } from "./model.ts";
  import { runTasks, shownTask } from "./run-tasks.ts";

  type Props = {
    ws: string;
    attempts: readonly Attempt[];
    /** A time as the page writes it. */
    time: (iso: string | null | undefined) => string;
    /** How long an attempt took, or has taken. */
    span: (from: string | null | undefined, to: string | null | undefined) => string;
  };
  let { ws, attempts, time, span }: Props = $props();

  let chosen = $state<string>();
  const tasks = $derived(runTasks(attempts));
  const task = $derived(shownTask(tasks, chosen));
  const failed = (a: Attempt) => attemptStateView(a.state).tone === "err";
  let title: HTMLElement | undefined = $state();

  /** Where the details are below the list, they take the focus, so that the choice is seen. */
  function choose(key: string) {
    chosen = key;
    if (window.matchMedia("(max-width: 1023px)").matches) title?.focus();
  }
</script>

<div class="jb-run">
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.attemptsLabel()}>
    <table class="k-grid k-grid--cards jb-rows">
      <thead>
        <tr>
          <th>{m.colTask()}</th>
          <th>{m.colState()}</th>
          <th>{m.colTook()}</th>
        </tr>
      </thead>
      <tbody>
        {#each tasks as t (t.key)}
          {@const v = attemptStateView(t.latest.state)}
          <tr class:jb-chosen={t.key === task?.key}>
            <td class="lead">
              <button class="jb-open" aria-current={t.key === task?.key} onclick={() => choose(t.key)}>{t.key}</button>
            </td>
            <td data-label={m.colState()}><span class={badgeClass(v.tone)}>{v.word}</span></td>
            <td data-label={m.colTook()}>{span(t.latest.started_at, t.latest.ended_at)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>

  {#if task}
    <section class="jb-detail" aria-labelledby="jb-detail-title">
      <h3 id="jb-detail-title" tabindex="-1" bind:this={title}>{m.taskTitle({ task: task.key })}</h3>
      <ol>
        {#each task.attempts as a (`${a.repair_pass}-${a.attempt}`)}
          {@const v = attemptStateView(a.state)}
          <li class:jb-detail-err={a === task.latest && failed(a)}>
            <p>
              <strong>{m.attemptTitle({ n: a.attempt })}</strong>
              <span class={badgeClass(v.tone)}>{v.word}</span>
              {#if a.repair_pass > 0}<span class="jb-quiet">{m.runRepairPass({ n: a.repair_pass })}</span>{/if}
            </p>
            {#if a.error_class}
              <p><code class="qy-error">{a.error_class}</code></p>
            {:else if failed(a)}
              <p class="jb-quiet">{m.failureNoClass()}</p>
            {/if}
            {#if a.replayed}<p class="jb-quiet">{m.attemptReplayed()}</p>{/if}
            {#if a.started_at}
              <p class="jb-quiet">
                <span>{m.runStarted({ time: time(a.started_at) })}</span>
                <span>{m.runTookLine({ took: span(a.started_at, a.ended_at) })}</span>
              </p>
            {/if}
            {#if a.query_ids.length > 0}
              <p>
                {#each a.query_ids as q, i (q)}
                  <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: q })}>{m.queryLink({ n: i + 1 })}</a>
                {/each}
              </p>
            {/if}
          </li>
        {/each}
      </ol>
    </section>
  {/if}
</div>
