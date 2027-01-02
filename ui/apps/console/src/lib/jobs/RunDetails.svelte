<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a run ran with, in the section at the right (under the page on a phone). -->
<script lang="ts">
  import "#lib/frame/row-details.css";
  import { resolve } from "$app/paths";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as d from "#lib/i18n/gen/run-details.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { principalText, runTook, triggerKindText, type Run } from "#lib/jobs/model.ts";
  import { longText, nameText } from "#lib/jobs/when.ts";

  let { ws, job, run, now }: { ws: string; /** As the address names it. */ job: string; run: Run; now: number } =
    $props();

  const loc = $derived(locale());
  const time = (iso: string | null | undefined) => nameText(iso, now, loc) || m.noValue();
  const items = $derived.by(() => {
    const took = runTook(run, now);
    const trigger = triggerKindText(run.trigger_kind);
    return [
      { label: d.factStartedBy(), value: run.actor ? `${trigger}, ${principalText(run.actor)}` : trigger },
      ...(run.fire_time ? [{ label: d.factPlanned(), value: time(run.fire_time) }] : []),
      { label: d.factStarted(), value: time(run.started_at) },
      ...(run.ended_at ? [{ label: d.factEnded(), value: time(run.ended_at) }] : []),
      { label: m.colTook(), value: took === undefined ? m.noValue() : longText(took, loc) },
      { label: m.colVersion(), value: run.job_version == null ? d.factJobDeleted() : String(run.job_version) },
      ...(run.repair_pass > 0 ? [{ label: d.factRepaired(), value: d.repairedTimes({ count: run.repair_pass }) }] : []),
      // The server does not send a run's cost yet; null means a size that ran has no rate.
      ...(run.cost == null
        ? []
        : [{ label: d.factCost(), value: new Intl.NumberFormat(loc).format(run.cost), note: d.factCostHelp() }]),
    ];
  });
  const parameters = $derived(Object.entries(run.parameters).sort(([a], [b]) => a.localeCompare(b)));
</script>

<dl class="rd-set jb-set">
  {#each items as item (item.label)}
    <div>
      <dt>{item.label}</dt>
      <dd>{item.value}</dd>
      {#if "note" in item}<dd class="jb-set-note">{item.note}</dd>{/if}
    </div>
  {/each}
  {#if run.replay_of}
    <div>
      <dt>{d.replayOf()}</dt>
      <dd>
        <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job, run: run.replay_of })}>{run.replay_of}</a>
      </dd>
    </div>
  {/if}
  {#each parameters as [key, value] (key)}
    <div>
      <dt><code>{key}</code></dt>
      <dd><code>{value}</code></dd>
    </div>
  {/each}
  <div>
    <dt>{d.factRunId()}</dt>
    <dd><code>{run.id}</code></dd>
  </div>
</dl>
