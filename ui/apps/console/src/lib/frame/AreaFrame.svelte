<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One area's frame and what keeps its open page current (`live.svelte.ts`). Mounted per area (the layouts key a
     workspace by name), so changing area ends the old one's reads. -->
<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, type Snippet } from "svelte";
  import { Live, setLive } from "#lib/api/live.svelte.ts";
  import Frame from "./Frame.svelte";
  import { type Area, keyRootOf } from "./menu";

  let { area, head, back, children }: { area: Area; head?: Snippet; back?: Snippet; children: Snippet } = $props();
  // The frame is remounted for another area, so the first value of `area` is the one this is for.
  // svelte-ignore state_referenced_locally
  const live = new Live(useQueryClient(), keyRootOf(area));
  setLive(live);
  onDestroy(() => live.destroy());
</script>

<Frame {area} {head} {back}>{@render children()}</Frame>
