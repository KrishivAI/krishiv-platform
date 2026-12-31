<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a month used: one large number, what it is of, and a thin bar where there is an amount to reach. -->
<script lang="ts">
  let { n, text, percent, label, over = false }: SpentProps = $props();

  type SpentProps = {
    n: string;
    text: string;
    /** How much of the amount is used; without it there is no bar. */
    percent?: number | undefined;
    /** The bar in words. */
    label?: string | undefined;
    over?: boolean;
  };
</script>

<div class="spent">
  <p><strong>{n}</strong>&#32;<span>{text}</span></p>
  {#if percent !== undefined}
    <progress class={{ over }} max="100" value={Math.min(100, percent)} aria-label={label}></progress>
  {/if}
</div>

<style>
  p {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    column-gap: var(--space-2);
    color: var(--text-2);
    font: var(--t-body-s);
  }
  strong {
    color: var(--text);
    font: 600 40px/48px var(--font-display);
    font-variant-numeric: tabular-nums;
  }
  progress {
    display: block;
    width: 100%;
    height: 4px;
    margin-top: var(--space-3);
    overflow: hidden;
    appearance: none;
    border: 0;
    border-radius: 2px;
    background: var(--surface-2);
    color: var(--text-2);
  }
  progress::-webkit-progress-bar {
    background: var(--surface-2);
  }
  progress::-webkit-progress-value {
    border-radius: 2px;
    background: var(--text-2);
  }
  progress::-moz-progress-bar {
    border-radius: 2px;
    background: var(--text-2);
  }
  .over::-webkit-progress-value {
    background: var(--err);
  }
  .over::-moz-progress-bar {
    background: var(--err);
  }
  @media (max-width: 767px) {
    strong {
      font-size: 32px;
      line-height: 40px;
    }
  }
</style>
