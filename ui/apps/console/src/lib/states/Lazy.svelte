<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- A part of a page whose code is loaded when it is opened. A chunk that does not load (the network, or a newer
     console replaced it) is said in its place, with a reload: only that gets the newer console's chunks, and a browser
     may keep a failed import. -->
<script lang="ts" generics="C">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/states.ts";
  import { loadPart } from "#lib/nav.ts";
  import ErrorState from "./ErrorState.svelte";

  let { load, children }: { load: () => Promise<{ default: C }>; children: Snippet<[C]> } = $props();
</script>

{#await loadPart(load) then { default: Part }}
  {@render children(Part)}
{:catch error}
  <ErrorState {error} title={m.partNotLoaded()} retryLabel={m.reload()} onRetry={() => location.reload()} />
{/await}
