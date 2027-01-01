<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What an alert's evaluations run on and what that costs: an evaluation starts a compute that stopped because it was
     idle, and one asked more often than the idle time never lets it stop. The API does not say which compute is the
     workspace's default, and a compute the person may not see is not in the list: then only what is always true shows. -->
<script lang="ts">
  import "./alerts.css";
  import { createQuery } from "@tanstack/svelte-query";
  import { minutesText } from "#lib/computes/model.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { price } from "#lib/computes/state.ts";
  import * as m from "#lib/i18n/gen/alerts-detail.ts";

  // `on`: the alert is evaluated on its schedule. One that is off keeps no compute running.
  let {
    ws,
    compute,
    every,
    on = true,
  }: { ws: string; compute: string | null; every: number | undefined; on?: boolean } = $props();

  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: compute !== null }));
  const sizes = createQuery(() => ({ ...computeSizesQuery(ws), enabled: compute !== null }));
  const found = $derived(compute === null ? undefined : computes.data?.items.find((c) => c.name === compute));
  const hourly = $derived(found ? price(sizes.data?.items.find((s) => s.name === found.size)) : null);
  const idle = $derived(found?.idle_timeout == null ? null : found.idle_timeout / 60);
</script>

<div class="al-text">
  <p>{compute === null ? m.costDefault() : m.costNamed({ compute })} {m.costStarts()}</p>
  {#if found}
    <p>
      {#if hourly}{m.costPrice({ price: hourly })}{/if}
      {#if idle === null}
        {m.costNever()}
      {:else if on && every !== undefined && every <= idle}
        {m.costKeeps({ idle: minutesText(Math.round(idle), true) })}
      {:else if every !== undefined}
        {m.costStops({ idle: minutesText(Math.round(idle), true) })}
      {/if}
    </p>
  {/if}
</div>
