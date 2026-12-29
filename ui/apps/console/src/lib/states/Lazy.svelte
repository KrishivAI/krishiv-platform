<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A part of a page whose code is loaded when it is opened. A chunk that does not load (the network, or a newer
     console replaced it) is said in its place, with a reload: only that gets the newer console's chunks, and a browser
     may keep a failed import. -->
<script lang="ts" generics="C">
  import type { Component, Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/states.ts";
  import { loadPart } from "#lib/nav.ts";
  import ErrorState from "./ErrorState.svelte";

  let {
    load,
    loading: Meanwhile,
    children,
  }: {
    load: () => Promise<{ default: C }>;
    /** Shown meanwhile (`Loading.svelte`), for a part that fills a page or a tab. The caller brings it: the frame and
     *  Home load this file and show none. */
    loading?: Component;
    /** Left out where the part shows itself elsewhere and only its failure is said here. */
    children?: Snippet<[C]>;
  } = $props();
</script>

{#await loadPart(load)}
  <Meanwhile />
{:then { default: Part }}
  {@render children?.(Part)}
{:catch error}
  <!-- Its place can be out of view of the button that asked for it. The margin keeps it clear of the top bar. -->
  <div class="k-not-loaded" {@attach (node) => node.scrollIntoView({ block: "nearest" })}>
    <ErrorState {error} title={m.partNotLoaded()} retryLabel={m.reload()} onRetry={() => location.reload()} />
  </div>
{/await}
