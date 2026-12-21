<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One line of text in an agent's form, with its help and what is wrong with it. -->
<script lang="ts">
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
  const id = $props.id();
</script>

<div class="k-field" class:k-field--error={error}>
  <label for="{id}-i">{label}</label>
  <input
    id="{id}-i"
    class="k-input"
    bind:this={input}
    bind:value
    autocomplete="off"
    aria-invalid={error ? "true" : undefined}
    aria-describedby={error ? `${id}-e ${id}-h` : `${id}-h`}
  />
  <p class="help" id="{id}-h">{help}</p>
  {#if error}<p class="k-field-msg" id="{id}-e">{error}</p>{/if}
</div>
