<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Where a job runs: automatic, a compute this person can use, or one of a size made for each run. The saved value
     stays chosen when the lists do not have it or cannot be read. With one compute there is no list: a saved
     job shows what it has. One that waits for a person to start it, that is a registered server or whose engine is too old for SQL
     tasks leaves a choice, so there the list stays. An empty value is a new job where nobody chose: it shows where that job will run. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { forJobs, newJobCompute, onlyCompute, sameCompute, takesJobs } from "#lib/computes/only.ts";
  import OnlyCompute from "#lib/computes/OnlyCompute.svelte";
  import { usableComputesQuery, type IdIn } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { computeChoices, computeText } from "#lib/jobs/compute-choice.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";

  let {
    ws,
    idIn,
    id,
    value,
    problem,
    onchange,
  }: {
    ws: string;
    /** Of a new job: the workspace it is saved in, whose computes are offered. */
    idIn?: IdIn | undefined;
    id: string;
    value: string;
    problem: string | undefined;
    onchange: (value: string) => void;
  } = $props();

  const computes = createQuery(() => usableComputesQuery(ws, idIn));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const usable = $derived(forJobs(computes.data?.items));
  const own = $derived(newJobCompute(usable));
  const now = $derived(value || own);
  const choices = $derived(computeChoices(usable, sizes.data?.items ?? [], now));
  const only = $derived(onlyCompute(usable));
  const settled = $derived(only !== undefined && takesJobs(only));
  const unread = $derived(computes.isError || sizes.isError);
</script>

{#if settled || computes.isPending}
  <OnlyCompute
    {id}
    label={em.formCompute()}
    text={value === "" && computes.isPending ? "\u00a0" : computeText(now)}
    {problem}
    move={only && own !== "auto" && !sameCompute(now, own)
      ? { name: only.name, onmove: () => onchange(own) }
      : undefined}
  />
{:else}
  <div class="k-field" class:k-field--error={problem}>
    <label for={id}>{em.formCompute()}</label>
    <select
      {id}
      class="k-select"
      bind:value={() => now, onchange}
      aria-invalid={problem ? "true" : undefined}
      aria-describedby={[problem ? `${id}-e` : "", unread ? `${id}-h` : ""].filter(Boolean).join(" ") || undefined}
    >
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
    {#if unread}<p class="help" id="{id}-h">{em.computeUnread()}</p>{/if}
    {#if problem}<p class="k-field-msg" id="{id}-e">{problem}</p>{/if}
  </div>
{/if}
