<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The key facts of one object in one strip under its title: owner, state, last change. At most five, short, and only
     those a person looks for first; the rest goes into the Details tab. Two columns on a phone.

       <Facts items={[{ label: m.owner(), value: name }, { label: m.lastRun(), value: lastRun }]} />
       with {#snippet lastRun()}<a href=…>…</a>{/snippet} -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import HelpTip from "./HelpTip.svelte";

  type Fact = { label: string; value: string | Snippet; help?: string };
  let { items }: { items: readonly Fact[] } = $props();
</script>

<dl class="k-facts">
  {#each items as fact (fact.label)}
    <div>
      <dt>
        {fact.label}{#if fact.help}<HelpTip topic={fact.label} help={fact.help} />{/if}
      </dt>
      <dd>
        {#if typeof fact.value === "string"}{fact.value}{:else}{@render fact.value()}{/if}
      </dd>
    </div>
  {/each}
</dl>
