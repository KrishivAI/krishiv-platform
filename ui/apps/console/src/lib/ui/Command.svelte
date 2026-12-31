<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A command to run elsewhere, with a button that copies it. The console never runs it. It wraps instead of widening a
     phone's page. -->
<script lang="ts">
  import * as r from "#lib/i18n/gen/backup-restore.ts";
  import Icon from "./Icon.svelte";

  let { command, label }: { command: string; label: string } = $props();
  let copied = $state(false);
  let failed = $state(false);

  async function copy() {
    failed = false;
    try {
      await navigator.clipboard.writeText(command);
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch {
      failed = true;
    }
  }
</script>

<div class="row command">
  <code>{command}</code>
  <button type="button" class="k-btn k-btn--sm" aria-label={label} onclick={copy}>
    <Icon name={copied ? "check" : "copy"} small />{r.copy()}
  </button>
  <span class="sr-only" role="status">{copied ? r.copied() : ""}</span>
</div>
{#if failed}<p class="k-field-msg" role="alert">{r.copyFailed()}</p>{/if}

<style>
  .command {
    flex-wrap: nowrap;
    align-items: flex-start;
  }
  code {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
</style>
