<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What changed between two texts of a query, line by line; a sentence when the texts are the same. -->
<script lang="ts">
  import "./alerts.css";
  import * as m from "#lib/i18n/gen/alerts-detail.ts";
  import { lineDiff } from "#lib/jobs/diff.ts";

  let { before, after, label }: { before: string; after: string; label: string } = $props();
  const lines = $derived(before === after ? [] : lineDiff(before.split("\n"), after.split("\n")));
</script>

{#if lines.length === 0}
  <p class="help">{m.querySame()}</p>
{:else}
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <pre class="k-diff al-diff" tabindex="0" role="region" aria-label={label}>{#each lines as l, i (i)}<span
        class={l.kind}
        >{l.text}
</span>{/each}</pre>
{/if}
