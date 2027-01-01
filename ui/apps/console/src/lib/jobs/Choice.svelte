<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A list of the usual answers, and "Other…" for the rare one: its own fields then stand under the list. They also do
     while the saved value is none of the usual ones, or one of them has a problem. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    id,
    label,
    value,
    options,
    problem = false,
    onchoose,
    children,
  }: {
    id: string;
    label: string;
    value: string;
    options: readonly (readonly [value: string, label: string])[];
    problem?: boolean;
    onchoose: (value: string) => void;
    /** The fields of the rare answer. */
    children: Snippet;
  } = $props();

  let other = $state(false);
  const own = $derived(other || problem || !options.some(([v]) => v === value));
  // They stay until a usual answer is chosen: also while the problem is corrected, and while what is typed there happens
  // to be a usual value (an empty time limit is one).
  $effect.pre(() => {
    if (own) other = true;
  });
</script>

<div class="k-field">
  <label for={id}>{label}</label>
  <span class="k-select-wrap">
    <select
      {id}
      class="k-select"
      bind:value={
        () => (own ? "own" : value),
        (v) => {
          other = v === "own";
          if (!other) onchoose(v);
        }
      }
    >
      {#each options as [v, words] (v)}<option value={v}>{words}</option>{/each}
      <option value="own">{em.choiceOwn()}</option>
    </select>
    <Icon name="cd" small />
  </span>
</div>
{#if own}{@render children()}{/if}
