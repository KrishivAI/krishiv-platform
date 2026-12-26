<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The rare fields of a form part, closed. What is set in them reads beside the title, and a problem in one of
     them opens it (it stays open while the problem is corrected), so a refusal's field can always take focus. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";

  let { set, problem, children }: { set: string[]; problem: boolean; children: Snippet } = $props();

  let open = $state(false);
  $effect.pre(() => {
    if (problem) open = true;
  });
</script>

<details class="jb-more" bind:open>
  <summary>{em.formMore()} <span class="muted">{set.join(" · ")}</span></summary>
  <div class="stack">{@render children()}</div>
</details>
