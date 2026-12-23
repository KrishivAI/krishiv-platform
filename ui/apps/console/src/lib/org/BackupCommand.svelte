<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A command to run on the host, with a button that copies it. The console never runs it. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/backups.ts";
  import Icon from "#lib/ui/Icon.svelte";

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

<div class="row bk-command">
  <code>{command}</code>
  <button type="button" class="k-btn k-btn--sm" aria-label={label} onclick={copy}>
    <Icon name={copied ? "check" : "copy"} small />{m.copy()}
  </button>
  <span class="sr-only" role="status">{copied ? m.copied() : ""}</span>
</div>
{#if failed}<p class="k-field-msg" role="alert">{m.copyFailed()}</p>{/if}
