<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Why the server refused something about backups: a sentence and, when it gave one, its advice with the commands
     marked. "Not set up" and "the worker is not running" arrive this way, each with what to run on the host. -->
<script lang="ts">
  import { fixPieces } from "#lib/health/fix.ts";
  import "./backups.css";
  import Icon from "#lib/ui/Icon.svelte";

  let { text, hint }: { text: string; hint?: string | undefined } = $props();
</script>

<div class="k-callout k-callout--err bk-refusal" role="alert">
  <Icon name="warn" />
  <div>
    <p>{text}</p>
    {#if hint}
      <p>
        {#each fixPieces(hint) as piece, i (i)}{#if piece.code}<code>{piece.text}</code>{:else}{piece.text}{/if}{/each}
      </p>
    {/if}
  </div>
</div>
