<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When a grant ends: an optional date and time, read in the time zone the console shows dates in. `read` answers
     the instant, `null` for an empty field, or `undefined` after it has said what is wrong and moved the focus here.
     `initial` is the end there is: left as it is, it is answered to the second it had, and
     it follows an `initial` that changes. -->
<script lang="ts">
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/access.ts";
  import { fromLocal, toLocal, zoneName } from "./ends.ts";

  let { initial, help }: { initial?: string | undefined; help: (p: { zone: string }) => string } = $props();
  const id = $props.id();
  const shown = (iso: string | undefined) => (iso === undefined ? "" : toLocal(Date.parse(iso), zoneName()));
  let text = $state(untrack(() => shown(initial)));
  let error = $state("");
  let input: HTMLInputElement | undefined = $state();

  let before = untrack(() => initial);
  $effect.pre(() => {
    if (initial === before) return;
    const was = shown(before);
    before = initial;
    untrack(() => {
      if (text === was) text = shown(initial);
    });
  });

  export function read(): string | null | undefined {
    const at = fromLocal(text, zoneName());
    // A half-typed date has an empty value too: it must not pass for "no end".
    const wrong = input?.validity.badInput === true || (text !== "" && at === undefined);
    const same = initial !== undefined && text === shown(initial);
    const iso = same ? initial : at === undefined ? null : new Date(at).toISOString();
    error = wrong ? m.endInvalid() : iso !== null && Date.parse(iso) <= Date.now() ? m.endFuture() : "";
    if (!error) return iso;
    input?.focus();
    return undefined;
  }
  export function clear(): void {
    text = "";
    error = "";
  }
</script>

<div class="k-field" class:k-field--error={error}>
  <label for="{id}-e">{m.endField()}</label>
  <input
    id="{id}-e"
    class="k-input"
    type="datetime-local"
    bind:this={input}
    bind:value={text}
    aria-invalid={error ? "true" : undefined}
    aria-describedby={error ? `${id}-e-m ${id}-e-h` : `${id}-e-h`}
  />
  <p class="help" id="{id}-e-h">{help({ zone: zoneName() })}</p>
  {#if error}<p class="k-field-msg" id="{id}-e-m">{error}</p>{/if}
</div>
