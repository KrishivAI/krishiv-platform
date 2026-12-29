<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The parameters' values for one run of a job, asked for by Run now. Loaded when it is opened. -->
<script lang="ts">
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/jobs.ts";

  let {
    defaults,
    busy,
    onrun,
  }: { defaults: Record<string, string>; busy: boolean; onrun: (values: Record<string, string>) => void } = $props();

  // The job's own values to start from; what is typed stays when the job is read again.
  const values = $state(untrack(() => ({ ...defaults })));
</script>

<form
  class="k-panel k-panel-body stack jb-form k-measure"
  aria-label={m.runParamsForm()}
  onsubmit={(e) => {
    e.preventDefault();
    onrun({ ...values });
  }}
>
  {#each Object.keys(values) as k (k)}
    <label class="k-field"><code>{k}</code><input class="k-input mono" bind:value={values[k]} /></label>
  {/each}
  <div><button class="k-btn k-btn--primary" disabled={busy}>{m.startRun()}</button></div>
</form>
