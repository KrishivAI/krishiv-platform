<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Where a job runs: automatic, a compute this person can use, or one of a size made for each run. The saved value
     stays chosen when the lists do not have it or cannot be read. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { usableComputesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { computeChoices } from "#lib/jobs/compute-choice.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    id,
    value,
    problem,
    onchange,
  }: { ws: string; id: string; value: string; problem: string | undefined; onchange: (value: string) => void } =
    $props();

  const computes = createQuery(() => usableComputesQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const choices = $derived(computeChoices(computes.data?.items ?? [], sizes.data?.items ?? [], value));
  const unread = $derived(computes.isError || sizes.isError);
</script>

<div class="k-field" class:k-field--error={problem}>
  <label for={id}>{em.formCompute()}</label>
  <span class="k-select-wrap">
    <select
      {id}
      class="k-select"
      bind:value={() => value, onchange}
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
    <Icon name="cd" small />
  </span>
  {#if unread}<p class="help" id="{id}-h">{em.computeUnread()}</p>{/if}
  {#if problem}<p class="k-field-msg" id="{id}-e">{problem}</p>{/if}
</div>
