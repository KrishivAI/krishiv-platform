<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What differs between two runs (Compare runs): one sentence, the runs side by side and the tasks (only what
     differs, unless asked) and the changed parts of the definition. -->
<script lang="ts">
  import { badgeClass } from "#lib/computes/badge.ts";
  import { durationText } from "#lib/format.ts";
  import * as cm from "#lib/i18n/gen/jobs-comparison.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { factsOf, taskChanged, taskDiffers, type ComparedAttempt, type Comparison, type Facts } from "./compare.ts";
  import DefinitionDiff from "./DefinitionDiff.svelte";
  import { attemptStateView, runStateView, runTook, type Run } from "./model.ts";

  const { c, now }: { c: Comparison; now: number } = $props();
  const loc = $derived(locale());
  const busy = (r: Run) => runStateView(r.state).busy;
  const time = (iso: string) => nameText(iso, now, loc, [c.a.queued_at, c.b.queued_at]);
  const tookText = (ms: number | null | undefined) => (ms == null ? m.noValue() : durationText(ms, loc));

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
  // The tasks that differ first, each part in the order of the job.
  const shown = $derived.by(() => {
    const differ = c.tasks.filter((t) => taskDiffers(t, c.definition));
    return onlyDiffer ? differ : [...differ, ...c.tasks.filter((t) => !taskDiffers(t, c.definition))];
  });
  // The rows of the runs table, those that differ first. The outcome and the time taken always show.
  type Row = { key: string; label: string; changed: boolean; always?: boolean; values?: [string, string] };
  const rows = $derived.by(() => {
    const all: Row[] = [
      ...(f.job ? [{ key: "job", label: cm.job(), changed: true, values: both((r) => r.job_name) }] : []),
      { key: "outcome", label: cm.outcome(), changed: f.outcome, always: true },
      {
        key: "version",
        label: cm.version(),
        changed: f.version === true,
        values: both((r) => String(r.job_version ?? cm.deleted())),
      },
      ...c.parameters.map((p): Row => ({
        key: `parameter ${p.field}`,
        label: cm.parameter({ name: p.field }),
        changed: true,
        values: [text(p.a), text(p.b)],
      })),
      { key: "took", label: cm.took(), changed: false, always: true, values: both((r) => tookText(runTook(r, now))) },
      { key: "queued", label: cm.queued(), changed: false, values: both((r) => time(r.queued_at)) },
    ];
    return [...all.filter((r) => r.changed), ...all.filter((r) => !r.changed && (r.always || !onlyDiffer))];
  });
  const both = (of: (r: Run) => string): [string, string] => [of(c.a), of(c.b)];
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
  <div class="jc-section-head">
    <h2 id="jc-runs">{cm.runsTitle()}</h2>
    <label class="c-filter jb-check">
      <input type="checkbox" bind:checked={onlyDiffer} />
      <span>{cm.onlyDiffer()}</span>
    </label>
  </div>
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" tabindex="0" role="region" aria-label={cm.runsLabel()}>
    <table class="k-grid k-grid--cards">
      <thead><tr><th>{cm.colWhat()}</th><th>{cm.runA()}</th><th>{cm.runB()}</th></tr></thead>
      <tbody>
        {#each rows as r (r.key)}
          <tr class:jc-changed={r.changed}>
            <td class="lead">
              {r.label}
              {#if r.changed}{@render changed()}{/if}
            </td>
            {#each [c.a, c.b] as run, i (i)}
              <td class:jc-value={r.values} data-label={i === 0 ? cm.runA() : cm.runB()}>
                {#if r.values}{r.values[i]}{:else}
                  {@const v = runStateView(run.state)}
                  <span class={badgeClass(v.tone)}>{v.word}</span>
                {/if}
              </td>
            {/each}
          </tr>
        {/each}
      </tbody>
    </table>
  </div>
</section>

<section class="jc-section" aria-labelledby="jc-tasks">
  <h2 id="jc-tasks">{cm.tasksTitle()}</h2>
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
    </p>
  {/if}
</section>

{#if c.definition && c.definition.length > 0}
  <section class="jc-section" aria-labelledby="jc-definition">
    <h2 id="jc-definition">{cm.definitionTitle()}</h2>
    <DefinitionDiff differences={c.definition} />
  </section>
{/if}
