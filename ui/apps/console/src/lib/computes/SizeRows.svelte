<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The sizes to choose from, a row each: its letter and what it has. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/computes-list.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { price, type ComputeSize } from "./model.ts";
  import { sizeShort } from "./rows.ts";

  const id = $props.id();
  let {
    sizes,
    value = $bindable(),
    error,
    disabled = false,
  }: { sizes: readonly ComputeSize[]; value: string; error?: string | undefined; disabled?: boolean } = $props();

  function line(s: ComputeSize): string {
    const cost = price(s);
    const has = sizeShort(s, locale());
    return cost === null ? has : m.sizePrice({ line: has, price: cost });
  }
</script>

<div
  class="k-field"
  role="radiogroup"
  aria-labelledby="{id}-label"
  aria-describedby={error ? `${id}-error` : undefined}
  data-problem={error ? "" : undefined}
  tabindex={error ? -1 : undefined}
>
  <span class="k-label" id="{id}-label">{m.size()}</span>
  <div class="cl-sizes">
    {#each sizes as s (s.name)}
      <label>
        <input type="radio" name={id} value={s.name} bind:group={value} {disabled} />
        <span><b>{s.name}</b><span class="has">{line(s)}</span></span>
      </label>
    {/each}
  </div>
  {#if error}<p class="k-field-msg" id="{id}-error">{error}</p>{/if}
</div>

<style>
  .cl-sizes label {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-height: 44px;
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--border);
    cursor: pointer;
  }
  .cl-sizes input {
    flex: none;
    width: 18px;
    height: 18px;
    margin: 0;
    accent-color: var(--gold);
  }
  b,
  .has {
    display: block;
  }
  b {
    font-weight: 600;
  }
  .has {
    color: var(--text-2);
  }
</style>
