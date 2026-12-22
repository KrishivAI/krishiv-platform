<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new webhook's signing secret, the one time it can be seen. The page drops it on Done. -->
<script lang="ts">
  import { onMount } from "svelte";
  import * as m from "#lib/i18n/gen/webhooks.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { name, secret, ondone }: { name: string; secret: string; ondone: () => void } = $props();

  let copied = $state(false);
  let field: HTMLInputElement | undefined = $state();
  onMount(() => field?.focus());

  async function copy() {
    try {
      await navigator.clipboard.writeText(secret);
      copied = true;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the secret is on the page to select by hand.
      field?.focus();
    }
  }
</script>

<div class="k-callout k-callout--ok wh-secret" role="status">
  <Icon name="check" />
  <div class="stack">
    <p>{m.secretReady({ name })}</p>
    <p>{m.secretUse()}</p>
    <div class="wh-secret-row">
      <input
        class="k-input mono"
        readonly
        value={secret}
        bind:this={field}
        aria-label={m.secretLabel({ name })}
        onfocus={(e) => e.currentTarget.select()}
      />
      <button class="k-btn" type="button" onclick={copy}>
        <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
      </button>
      <button class="k-btn k-btn--ghost" type="button" onclick={ondone}>{m.done()}</button>
    </div>
  </div>
</div>
