<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- In place of a compute select while there is one compute: what is saved, as text. When that is something else (saved
     while there were more computes, or one that is gone) a button moves it to the one there is. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/only-compute.ts";

  let {
    id,
    label,
    text,
    problem,
    move,
  }: {
    id: string;
    label: string;
    /** What is saved, in words. */
    text: string;
    problem?: string | undefined;
    /** Moves it to the only compute; undefined when it is there already. */
    move?: { name: string; onmove: () => void } | undefined;
  } = $props();

  let shown = $state<HTMLElement>();
  function use() {
    move?.onmove();
    // The button goes away; the focus stays at the field.
    shown?.focus();
  }
</script>

<div class="k-field" class:k-field--error={problem} role="group" aria-labelledby="{id}-l">
  <span class="k-label" id="{id}-l">{label}</span>
  <p {id} bind:this={shown} tabindex="-1" data-problem={problem ? "" : undefined}>{text}</p>
  {#if problem}<p class="k-field-msg" id="{id}-e">{problem}</p>{/if}
  {#if move}
    <div>
      <button type="button" class="k-btn k-btn--sm" aria-describedby={problem ? `${id}-e` : undefined} onclick={use}>
        {m.runHere({ compute: move.name })}
      </button>
    </div>
  {/if}
</div>

<style>
  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
</style>
