<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One answer out of a few, a row each with lines between; a row can have a second line. -->
<script lang="ts" generics="T extends string">
  const id = $props.id();
  let {
    label,
    labelledby,
    choices,
    value,
    disabled = false,
    onchoose,
  }: {
    /** Shown above the rows; or `labelledby`, a heading that stands there already. */
    label?: string;
    labelledby?: string;
    choices: readonly { value: T; label: string; line?: string }[];
    value: T | undefined;
    disabled?: boolean;
    onchoose: (value: T) => void;
  } = $props();
</script>

<div class="k-field" role="radiogroup" aria-labelledby={labelledby ?? `${id}-label`}>
  {#if label}<span class="k-label" id="{id}-label">{label}</span>{/if}
  <div class="rows">
    {#each choices as c (c.value)}
      <label>
        <input
          type="radio"
          name={id}
          value={c.value}
          checked={value === c.value}
          {disabled}
          onchange={() => onchoose(c.value)}
        />
        <span>
          {c.label}{#if c.line}<span class="line">{c.line}</span>{/if}
        </span>
      </label>
    {/each}
  </div>
</div>

<style>
  .rows {
    border-top: 1px solid var(--border);
  }
  label {
    display: flex;
    gap: var(--space-3);
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--border);
    font-weight: 500;
    cursor: pointer;
  }
  input {
    flex: none;
    width: 18px;
    height: 18px;
    margin: 2px 0 0;
    accent-color: var(--gold);
  }
  .line {
    display: block;
    color: var(--muted);
    font-weight: 400;
  }
  @media (pointer: coarse), (max-width: 767px) {
    label {
      align-items: center;
      min-height: 44px;
    }
    input {
      margin: 0;
    }
  }
</style>
