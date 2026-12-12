<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- The support id of a failed call (the request's trace id, TA6.4), with a copy button. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/states.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { id }: { id: string } = $props();
  let copied = $state(false);

  async function copy() {
    try {
      await navigator.clipboard.writeText(id);
      copied = true;
      setTimeout(() => (copied = false), 2000);
    } catch {
      // No clipboard (an insecure origin, a denied permission): the id is on the page to select by hand.
    }
  }
</script>

<span class="k-support">
  {m.supportId()} <code>{id}</code>
  <button class="k-btn k-btn--sm k-btn--ghost" onclick={copy}>
    <Icon name={copied ? "check" : "copy"} small />{copied ? m.copied() : m.copy()}
  </button>
</span>
