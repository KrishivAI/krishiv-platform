<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- Loading: a skeleton in the final layout at once, the stage name past 1 s, and past
     10 s a line that it is still working with Cancel when the work can be cancelled. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/states.ts";

  let { stage, lines = 3, onCancel }: { stage?: string; lines?: number; onCancel?: () => void } = $props();
  let elapsed = $state(0);

  $effect(() => {
    const started = Date.now();
    const timer = setInterval(() => (elapsed = Date.now() - started), 250);
    return () => clearInterval(timer);
  });
  const widths = ["w80", "w60", "w40"];
</script>

<div class="k-loading" role="status" aria-live="polite" aria-busy="true">
  {#each { length: lines }, i (i)}
    <span class={["k-skel", widths[i % widths.length]]}></span>
  {/each}
  <p class="muted">
    {#if elapsed >= 1000 && stage}{m.loadingStage({ stage })}{:else}<span class="sr-only">{m.loading()}</span>{/if}
  </p>
  {#if elapsed >= 10_000}
    <p class="muted">{m.stillWorking()}</p>
    {#if onCancel}<button class="k-btn" onclick={onCancel}>{m.cancel()}</button>{/if}
  {/if}
</div>
