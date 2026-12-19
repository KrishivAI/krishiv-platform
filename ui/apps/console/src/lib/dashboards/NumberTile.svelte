<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A number panel: the first row's value, and its change when the query returns the period before as a second row. -->
<script lang="ts">
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { NumberData } from "./rows.ts";
  import { changeText, fullText, valueText } from "./text.ts";

  let { data }: { data: NumberData } = $props();
</script>

<p class="db-value" title={data.value === null ? undefined : fullText(data.value, locale())}>
  {data.value === null ? data.text : valueText(data.value, locale())}
</p>
{#if data.value !== null && data.before !== null}
  <p class="db-change">{changeText(data.value, data.before, locale())}</p>
{/if}
