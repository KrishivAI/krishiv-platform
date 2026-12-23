<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- In place of "not found" when the server says the item may be asked for: the request form, loaded only then. -->
<script lang="ts">
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { Offer } from "./offer.ts";

  let { ws, offer, heading = 1 }: { ws: string; offer: Offer; heading?: 1 | 2 } = $props();
</script>

{#key offer.object}
  <Lazy load={() => import("./RequestAccess.svelte")} loading={Loading}>
    {#snippet children(RequestAccess)}<RequestAccess {ws} {offer} {heading} />{/snippet}
  </Lazy>
{/key}
