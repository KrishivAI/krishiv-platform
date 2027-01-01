<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The one period for all charts of a dashboard, in its head. "Custom" asks for the two ends in a window whose code
     is loaded then. The page keeps the choice (it holds it in the address). -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { offeredRanges } from "./choices.ts";
  import { rangeText } from "./text.ts";

  let { own, range, choose }: { own: string; range: string; choose: (range: string) => void } = $props();

  const offered = $derived(offeredRanges(own));
  let asked = $state(false);
  let open = $state(false);
  const load = () => import("./CustomPeriod.svelte");
</script>

<span class="k-select-wrap db-period">
  <select
    class="k-select"
    aria-label={m.period()}
    value={range}
    onchange={(e) => {
      const picked = e.currentTarget.value;
      if (picked !== "custom") return choose(picked);
      // The list goes on showing the period in force until another one is chosen.
      e.currentTarget.value = range;
      asked = open = true;
    }}
  >
    {#each offered as r (r)}<option value={r}>{rangeText(r, locale())}</option>{/each}
    {#if !offered.includes(range)}<option value={range}>{rangeText(range, locale())}</option>{/if}
    <option value="custom">{m.customPeriod()}</option>
  </select>
  <Icon name="cd" small />
</span>
{#if asked}
  <Lazy {load}>
    {#snippet children(CustomPeriod)}<CustomPeriod bind:open {range} {choose} />{/snippet}
  </Lazy>
{/if}
