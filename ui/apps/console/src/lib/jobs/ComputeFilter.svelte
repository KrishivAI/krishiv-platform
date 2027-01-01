<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The jobs list's compute filter: any, automatic, a shared compute, or a job compute size. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { forJobs } from "#lib/computes/only.ts";
  import { usableComputesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { computeChoices } from "./compute-choice.ts";

  let { ws, value, onchange }: { ws: string; value: string; onchange: (value: string) => void } = $props();

  const computes = createQuery(() => usableComputesQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const choices = $derived(computeChoices(forJobs(computes.data?.items), sizes.data?.items ?? [], value || "auto"));
</script>

<label class="k-filter">
  <span>{m.filterCompute()}</span>
  <select class="k-select" bind:value={() => value, onchange}>
    <option value="">{m.filterComputeAny()}</option>
    <option value="auto">{em.computeAuto()}</option>
    {#if choices.other !== null}<option value={choices.other}>{choices.other}</option>{/if}
    {#if choices.shared.length > 0}
      <optgroup label={em.computeShared()}>
        {#each choices.shared as c (c.value)}<option value={c.value}>{c.name}</option>{/each}
      </optgroup>
    {/if}
    {#if choices.sizes.length > 0}
      <optgroup label={em.computeSizes()}>
        {#each choices.sizes as c (c.value)}<option value={c.value}>{c.name}</option>{/each}
      </optgroup>
    {/if}
  </select>
</label>
