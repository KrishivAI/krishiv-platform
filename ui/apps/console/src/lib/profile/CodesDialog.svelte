<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The recovery codes, shown once after the first second step. Loaded when there are codes to show, for the page's
     size budget. The page empties `codes` when this closes. -->
<script lang="ts">
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/profile.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { open = $bindable(false), codes }: { open?: boolean; codes: string[] } = $props();

  let copied = $state(false);
  $effect(() => {
    if (!open) copied = false;
  });
  async function copyCodes() {
    try {
      await navigator.clipboard.writeText(codes.join("\n"));
      copied = true;
    } catch {
      // No clipboard: the codes are on the page to select by hand.
    }
  }
</script>

<Confirm bind:open title={m.codesTitle()} action={m.codesDone()} onconfirm={() => (open = false)}>
  <p>{m.codesBody()}</p>
  <ul class="p-codes mono" aria-label={m.codesTitle()}>
    {#each codes as c (c)}<li>{c}</li>{/each}
  </ul>
  <button class="k-btn" type="button" onclick={copyCodes}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.codesCopied() : m.codesCopy()}
  </button>
</Confirm>
