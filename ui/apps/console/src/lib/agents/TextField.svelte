<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One line of text in an agent's form, with its help and what is wrong with it. -->
<script lang="ts">
  import Field from "#lib/ui/Field.svelte";

  let {
    value = $bindable(""),
    label,
    help,
    error = "",
    input = $bindable(),
  }: {
    value?: string;
    label: string;
    help: string;
    error?: string;
    input?: HTMLInputElement | undefined;
  } = $props();
</script>

<Field {label} {help} {error}>
  {#snippet control(at)}
    <input class="k-input" {...at} bind:this={input} bind:value autocomplete="off" />
  {/snippet}
</Field>
