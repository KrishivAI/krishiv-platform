<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The two ends of a period of one's own. -->
<script lang="ts">
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { instantOf, localOf, readRange } from "./choices.ts";

  let {
    open = $bindable(),
    range,
    choose,
  }: { open: boolean; range: string; choose: (range: string) => void } = $props();

  const id = $props.id();
  let from = $state("");
  let to = $state("");
  let sent = $state(false);
  $effect(() => {
    if (!open) return;
    untrack(() => {
      const now = readRange(range);
      sent = false;
      from = now && "from" in now ? localOf(now.from) : "";
      to = now && "from" in now ? localOf(now.to) : "";
    });
  });
  const ends = $derived({ from: instantOf(from), to: instantOf(to) });
  const bad = $derived(ends.from !== null && ends.to !== null && Date.parse(ends.from) >= Date.parse(ends.to));

  function apply() {
    sent = true;
    if (bad || ends.from === null || ends.to === null) return;
    open = false;
    choose(`${ends.from}/${ends.to}`);
  }
</script>

<FormDialog bind:open title={m.period()} action={m.apply()} onsubmit={apply}>
  <div class="k-field">
    <label class="k-label" for="{id}-from">{m.from()}</label>
    <input
      class="k-input"
      id="{id}-from"
      type="datetime-local"
      aria-invalid={sent && ends.from === null}
      bind:value={from}
    />
  </div>
  <div class="k-field" class:k-field--error={bad}>
    <label class="k-label" for="{id}-to">{m.to()}</label>
    <input
      class="k-input"
      id="{id}-to"
      type="datetime-local"
      aria-invalid={bad || (sent && ends.to === null)}
      bind:value={to}
    />
    {#if bad}<span class="k-field-msg" role="alert">{m.badRange()}</span>{/if}
  </div>
</FormDialog>
