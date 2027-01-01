<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A job's last runs as small bars, the newest at the right. The list knows a run's state and not how long it took, so
     a bar's height says the state too: a failed run is low and red, and colour never says it alone. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { recentLabel, runStateView, type RunBrief } from "./model.ts";
  import { atText } from "./when.ts";

  let { runs, now, locale }: { /** Newest first. */ runs: readonly RunBrief[]; now: number; locale?: string } =
    $props();
</script>

<!-- A job that has not run keeps the place, so the rows' ends stay in one line. -->
<div class="jb-bars">
  {#if runs.length > 0}
    <span class="sr-only">{recentLabel(runs)}</span>
    {#each runs.toReversed() as r (r.id)}
      {@const v = runStateView(r.state)}
      <span
        class={["jb-bar", v.tone === "err" && "jb-bar--err", v.busy && "jb-bar--busy"]}
        aria-hidden="true"
        title={m.runTitle({ state: v.word, time: atText(r.queued_at, now, locale) })}
      ></span>
    {/each}
  {/if}
</div>
