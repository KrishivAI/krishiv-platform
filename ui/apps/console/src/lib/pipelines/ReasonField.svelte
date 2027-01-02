<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Why a person does something dangerous to a table that is read live: kept in the audit log. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/pipelines-streams.ts";
  import Field from "#lib/ui/Field.svelte";

  let { reason = $bindable(), error }: { reason: string; error: string | undefined } = $props();
</script>

<Field label={m.reason()} help={m.reasonHelp()} {...error ? { error } : {}}>
  {#snippet control(at)}<textarea {...at} class="k-textarea" rows="2" bind:value={reason}></textarea>{/snippet}
</Field>
