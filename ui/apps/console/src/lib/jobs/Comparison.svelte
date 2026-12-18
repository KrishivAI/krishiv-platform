<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What differs between two runs (Compare runs): one sentence, the runs side by side, the tasks (only those that
     differ, unless asked) and the changed parts of the definition. -->
<script lang="ts">
  import { badgeClass } from "#lib/computes/model.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import * as cm from "#lib/i18n/gen/jobs-comparison.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { factsOf, taskChanged, taskDiffers, type ComparedAttempt, type Comparison, type Facts } from "./compare.ts";
  import DefinitionDiff from "./DefinitionDiff.svelte";
  import { attemptStateView, runStateView, runTook, type Run } from "./model.ts";

  const { c, now }: { c: Comparison; now: number } = $props();
  const loc = $derived(locale());
  const busy = (r: Run) => runStateView(r.state).busy;
  const time = (iso: string) => startedText(iso, now, loc);
  const tookText = (ms: number | null | undefined) => (ms == null ? m.noValue() : durationText(ms, loc));
  const count = (n: number | null | undefined) => (n == null ? m.noValue() : new Intl.NumberFormat(loc).format(n));
  const bytes = (n: number | null | undefined) => (n == null ? m.noValue() : dataBytes(n, loc));

  const FACTS = ["job", "outcome", "version", "definition", "parameters"] as const;
  const factText: Record<(typeof FACTS)[number], () => string> = {
    job: cm.factJob,
    outcome: cm.factOutcome,
    version: cm.factVersion,
    definition: cm.factDefinition,
    parameters: cm.factParameters,
  };
  const list = (parts: string[]) => new Intl.ListFormat(loc, { type: "conjunction" }).format(parts);
  function sentence(f: Facts): { differ: string; same: string } {
    const differ = FACTS.filter((k) => f[k]).map((k) => factText[k]());
    if (f.tasks > 0) differ.push(cm.factTasks({ count: f.tasks }));
    const same = FACTS.filter((k) => f[k] === false && k !== "job").map((k) => factText[k]());
    if (f.tasks === 0) same.push(cm.factNoTasks());
    return { differ: list(differ), same: list(same) };
  }

  let onlyDiffer = $state(true);
  const f = $derived(factsOf(c));
  const s = $derived(sentence(f));
  const shown = $derived(c.tasks.filter((t) => !onlyDiffer || taskDiffers(t, c.definition)));
  const text = (v: unknown) => (v === undefined || v === null ? cm.notSet() : String(v));
</script>

{#snippet changed()}<span class="k-badge k-badge--warn k-badge--nodot">{cm.changed()}</span>{/snippet}

{#snippet pair(
  x: ComparedAttempt | null | undefined,
  y: ComparedAttempt | null | undefined,
  of: (t: ComparedAttempt) => string,
)}
  <dl class="jc-pair">
    <dt>A</dt>
    <dd>{x ? of(x) : m.noValue()}</dd>
    <dt>B</dt>
    <dd>{y ? of(y) : m.noValue()}</dd>
  </dl>
{/snippet}

{#snippet outcome(t: ComparedAttempt | null | undefined)}
  <dd>
    {#if t}
      {@const v = attemptStateView(t.state)}
      <span class={badgeClass(v.tone)}>{v.word}</span>
      {#if t.replayed}<span class="jb-quiet">{cm.replayed()}</span>{/if}
    {:else}
      <span class="jb-quiet">{cm.notRun()}</span>
    {/if}
  </dd>
{/snippet}

<div class="k-callout" role="status">
  {#if s.differ}
    <p><strong>{cm.differ({ what: s.differ })}</strong></p>
    {#if s.same}<p>{cm.same({ what: s.same })}</p>{/if}
  {:else}
    <p><strong>{f.definition === undefined ? cm.noDifferenceKnown() : cm.noDifference()}</strong></p>
  {/if}
  {#if f.definition === undefined}<p>{cm.noDefinition()}</p>{/if}
  {#if busy(c.a) || busy(c.b)}<p>{cm.moving()}</p>{/if}
</div>

<section class="jc-section" aria-labelledby="jc-runs">
  <h2 id="jc-runs">{cm.runsTitle()}</h2>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={cm.runsLabel()}>
    <table class="k-grid k-grid--cards">
      <thead><tr><th>{cm.colWhat()}</th><th>{cm.runA()}</th><th>{cm.runB()}</th></tr></thead>
      <tbody>
        {#if f.job}
          <tr class="jc-changed">
            <td class="lead">{cm.job()} {@render changed()}</td>
            <td data-label={cm.runA()}>{c.a.job_name}</td>
            <td data-label={cm.runB()}>{c.b.job_name}</td>
          </tr>
        {/if}
        <tr class:jc-changed={f.outcome}>
          <td class="lead">
            {cm.outcome()}
            {#if f.outcome}{@render changed()}{/if}
          </td>
          {#each [c.a, c.b] as r, i (i)}
            {@const v = runStateView(r.state)}
            <td data-label={i === 0 ? cm.runA() : cm.runB()}><span class={badgeClass(v.tone)}>{v.word}</span></td>
          {/each}
        </tr>
        <tr class:jc-changed={f.version}>
          <td class="lead">
            {cm.version()}
            {#if f.version}{@render changed()}{/if}
          </td>
          <td data-label={cm.runA()}>{c.a.job_version ?? cm.deleted()}</td>
          <td data-label={cm.runB()}>{c.b.job_version ?? cm.deleted()}</td>
        </tr>
        <tr>
          <td class="lead">{cm.queued()}</td>
          <td data-label={cm.runA()}>{time(c.a.queued_at)}</td>
          <td data-label={cm.runB()}>{time(c.b.queued_at)}</td>
        </tr>
        <tr>
          <td class="lead">{cm.took()}</td>
          <td data-label={cm.runA()}>{tookText(runTook(c.a, now))}</td>
          <td data-label={cm.runB()}>{tookText(runTook(c.b, now))}</td>
        </tr>
        {#each c.parameters as p (p.field)}
          <tr class="jc-changed">
            <td class="lead">{cm.parameter({ name: p.field })} {@render changed()}</td>
            <td class="jc-value" data-label={cm.runA()}>{text(p.a)}</td>
            <td class="jc-value" data-label={cm.runB()}>{text(p.b)}</td>
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>

<section class="jc-section" aria-labelledby="jc-tasks">
  <div class="jc-section-head">
    <h2 id="jc-tasks">{cm.tasksTitle()}</h2>
    {#if c.tasks.length > 0}
      <label class="c-filter jb-check">
        <input type="checkbox" bind:checked={onlyDiffer} />
        <span>{cm.onlyDiffer()}</span>
      </label>
    {/if}
  </div>
  {#if c.tasks.length === 0}
    <p class="jb-quiet">{cm.noTasks()}</p>
  {:else}
    {#if shown.length > 0}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={cm.tasksLabel()}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{m.colTask()}</th>
              <th>{cm.outcome()}</th>
              <th>{cm.took()}</th>
              <th>{cm.colRows()}</th>
              <th>{cm.colRead()}</th>
              <th>{cm.colCode()}</th>
            </tr>
          </thead>
          <tbody>
            {#each shown as t (t.task_key)}
              {@const differs = taskDiffers(t, c.definition)}
              {@const code = taskChanged(c.definition, t.task_key)}
              <tr class:jc-changed={differs}>
                <td class="lead" data-label={m.colTask()}>
                  {t.task_key}
                  {#if differs}{@render changed()}{/if}
                </td>
                <td data-label={cm.outcome()}>
                  <dl class="jc-pair">
                    <dt>A</dt>
                    {@render outcome(t.a)}
                    <dt>B</dt>
                    {@render outcome(t.b)}
                  </dl>
                </td>
                <td data-label={cm.took()}>{@render pair(t.a, t.b, (x) => tookText(x.duration_ms))}</td>
                <td data-label={cm.colRows()}>{@render pair(t.a, t.b, (x) => count(x.rows_written))}</td>
                <td data-label={cm.colRead()}>{@render pair(t.a, t.b, (x) => bytes(x.bytes_scanned))}</td>
                <td class="jc-code" data-label={cm.colCode()}>
                  {#if code}<a href="#jc-definition">{cm.codeChanged()}</a>
                  {:else}{code === undefined ? cm.codeUnknown() : cm.codeSame()}{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
    {/if}
    <p class="jb-quiet jc-rule">
      {f.tasks === 0 ? cm.noneDiffer() : cm.differCount({ n: f.tasks, total: c.tasks.length })}
      {cm.sameRule()}
    </p>
  {/if}
</section>

{#if c.definition && c.definition.length > 0}
  <section class="jc-section" aria-labelledby="jc-definition">
    <h2 id="jc-definition">{cm.definitionTitle()}</h2>
    <DefinitionDiff differences={c.definition} />
  </section>
{/if}
{#if c.tasks.some((t) => (t.a ?? t.b)?.task_kind === "python")}<p class="jb-quiet">{cm.pythonNote()}</p>{/if}
