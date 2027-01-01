<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- After how long without a query the compute stops. A time that was set elsewhere stays in the list. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/computes-list.ts";
  import Field from "#lib/ui/Field.svelte";
  import { IDLE_CHOICES } from "./model.ts";
  import { idleText } from "./rows.ts";

  let {
    value = $bindable(),
    other,
    error,
    disabled = false,
  }: { value: number | null; other?: number | null; error?: string | undefined; disabled?: boolean } = $props();

  const choices = $derived(
    other === undefined || IDLE_CHOICES.includes(other) ? IDLE_CHOICES : [other, ...IDLE_CHOICES],
  );
</script>

<Field label={m.stopsWhenIdle()} {...error ? { error } : {}}>
  {#snippet control(at)}
    <span class="k-select-wrap">
      <select class="k-select" {...at} {disabled} bind:value>
        {#each choices as c (c)}<option value={c}>{idleText(c)}</option>{/each}
      </select>
    </span>
  {/snippet}
</Field>
