<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Certified" or "Deprecated" beside an object's kind. Nothing while it is read, and nothing when it cannot be. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/certification.ts";
  import { certificationsQuery, markOf } from "./certification.ts";

  let { ws, object }: { ws: string; object: string } = $props();

  const all = createQuery(() => certificationsQuery(ws));
  const mark = $derived(markOf(all.data?.find((c) => c.object === object)));
</script>

{#if mark === "certified"}
  <span class="k-badge k-badge--ok">{m.certified()}</span>
{:else if mark === "changed"}
  <span class="k-badge k-badge--warn">{m.certifiedChanged()}</span>
{:else if mark === "deprecated"}
  <span class="k-badge k-badge--warn">{m.deprecated()}</span>
{/if}
