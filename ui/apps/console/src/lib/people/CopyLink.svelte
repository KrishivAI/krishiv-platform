<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A link that is shown once, to select or to copy. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/invitepeople.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import "./give.css";

  let {
    url,
    label,
    main = false,
  }: { url: string; label: string; /** The window's one main button. */ main?: boolean } = $props();
  let copied = $state(false);
  async function copy() {
    try {
      await navigator.clipboard.writeText(url);
      copied = true;
    } catch {
      // No clipboard (an insecure origin, a denied permission): the link is there to select by hand.
    }
  }
</script>

<span class="g-link">
  <input class="k-input mono" readonly value={url} aria-label={label} onfocus={(e) => e.currentTarget.select()} />
  <button type="button" class={["k-btn", main && "k-btn--primary"]} onclick={copy}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
  </button>
</span>
