<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The computes whose size looks too small or too large for their queries, for admins. Nothing is shown while there is
     no advice: that a compute is not listed does not say that its size is right, so the page does not say it either. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/sizeadvice.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { joined } from "#lib/settings/joined.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import { sizeAdviceQuery, type ComputeSizeAdvice } from "./advice.ts";
  import { dayText } from "./model.ts";

  let { ws }: { ws: string } = $props();

  const advice = createQuery(() => sizeAdviceQuery(ws));
  const nf = $derived(new Intl.NumberFormat(locale()));
  const id = $props.id();

  function lineOf(a: ComputeSizeAdvice): string {
    const f = a.figures;
    const short = [
      f.out_of_memory_aborts > 0 ? m.outOfMemory({ count: f.out_of_memory_aborts }) : "",
      f.spilled_queries > 0 ? m.spilled({ count: f.spilled_queries }) : "",
      m.onDays({ short: nf.format(f.days_short_of_memory), days: nf.format(f.days_with_queries) }),
    ];
    return joined([
      ...(a.direction === "larger" ? short : []),
      a.concurrency_lowered_to != null ? m.lowered({ count: a.concurrency_lowered_to }) : "",
      a.reason === "low_use" ? m.fits() : "",
      a.extra_cost != null ? m.costsMore({ n: nf.format(a.extra_cost) }) : "",
      a.saving != null ? m.saves({ n: nf.format(a.saving) }) : "",
    ]);
  }
</script>

{#if advice.isLoadingError || advice.data?.items.length}
  <section class="k-part" aria-labelledby={id}>
    <div class="k-part-head">
      <div class="head">
        <h2 {id}>{m.title()}</h2>
        {#if advice.data}
          <HelpTip
            topic={m.title()}
            help={m.help({ from: dayText(advice.data.from, locale()), to: dayText(advice.data.to, locale()) })}
          />
        {/if}
      </div>
    </div>
    {#if advice.data}
      <ul class="k-list k-list--facts" aria-labelledby={id}>
        {#each advice.data.items as a (a.compute_id)}
          <ListRow
            icon="cpu"
            name={a.compute_name}
            href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: a.compute_name })}
            line={lineOf(a)}
            end={m.change({ size: a.size, advised: a.advised_size })}
          />
        {/each}
      </ul>
    {:else}
      <ErrorState read error={advice.error} onRetry={() => advice.refetch()} />
    {/if}
  </section>
{/if}

<style>
  .head {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }
  h2 {
    font: var(--t-section);
  }
</style>
