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
  function select(at: HTMLInputElement) {
    at.select();
    // A field too narrow for the link shows its start, so that one sees what it is. The browser scrolls after the focus.
    requestAnimationFrame(() => (at.scrollLeft = 0));
  }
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
  <input class="k-input mono" readonly value={url} aria-label={label} onfocus={(e) => select(e.currentTarget)} />
  <button type="button" class={["k-btn", main && "k-btn--primary"]} onclick={copy}>
    <Icon name={copied ? "check" : "copy"} />{copied ? m.copied() : m.copy()}
  </button>
</span>
