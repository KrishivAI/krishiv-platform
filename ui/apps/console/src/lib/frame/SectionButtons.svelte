<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top bar's buttons that open and close the sections beside the page, each only where the page has the section. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/sections.ts";
  import { layout } from "./section-layout.svelte.ts";
  import { sections } from "./sections.svelte.ts";
</script>

{#snippet button(side: "left" | "right", label: string, line: string)}
  <button
    class="k-btn k-btn--icon k-btn--ghost k-section-btn"
    aria-label={label}
    aria-pressed={layout.width[side] > 0}
    aria-controls="k-{side}"
    onclick={() => layout.toggle(side)}
  >
    <svg class="i" viewBox="0 0 24 24" aria-hidden="true" focusable="false">
      <rect x="3" y="4" width="18" height="16" rx="2" /><path d={line} />
    </svg>
  </button>
{/snippet}

{#if sections.left}{@render button("left", m.left(), "M9 4v16")}{/if}
{#if sections.right}{@render button("right", m.right(), "M15 4v16")}{/if}
