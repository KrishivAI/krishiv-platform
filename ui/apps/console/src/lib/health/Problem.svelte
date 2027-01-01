<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One thing that is wrong with the install, above the page's lists: what happened, what it means or what to do, and
     behind a press what the support asks for. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/system.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    title,
    tone = "err",
    support,
    children,
  }: {
    title: string;
    tone?: "err" | "warn";
    /** Names and values, not translated: they are read out to the support. */
    support: readonly (readonly [string, string])[];
    children?: Snippet;
  } = $props();
</script>

<section class={["k-error", tone === "warn" && "sy-warn"]}>
  <Icon name={tone} />
  <h2>{title}</h2>
  {#if children}<p>{@render children()}</p>{/if}
  <details class="sy-support">
    <summary>{m.forSupport()}</summary>
    <dl>
      {#each support as [name, value] (name)}<div>
          <dt>{name}</dt>
          <dd>{value}</dd>
        </div>{/each}
    </dl>
  </details>
</section>
