<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Said where a passkey would be offered, when the page is open at another address than the console's own
     (address.ts): why there is none, and the link to the same page there. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/auth.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let { href }: { href: string } = $props();
</script>

<div class="k-callout k-callout--warn" role="status">
  <Icon name="warn" />
  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the console's own origin, checked by address.ts -->
  <p>{m.wrongAddress()} <a {href}>{new URL(href).origin}</a></p>
</div>
