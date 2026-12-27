<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The top of the Usage page, whatever period the page shows: this month against its budgets, and what grew most in
     the last week. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { usageKeys as keys } from "#lib/usage/keys.ts";
  import MonthBudget from "#lib/usage/MonthBudget.svelte";
  import { measureText, type GroupKey, type Row } from "#lib/usage/model.ts";
  import { driverGroup, driverOf, weeksOf } from "#lib/usage/trend.ts";

  let {
    ws,
    by,
    hrefOf,
  }: {
    ws: string;
    /** What the page's rows are grouped by. */
    by: GroupKey;
    /** The page of what a row names, if there is one the reader may open. */
    hrefOf: (r: Row, by: GroupKey) => string | undefined;
  } = $props();

  const loc = $derived(locale());
  // The last seven whole days against the seven before. It is an extra, so a failure here says nothing.
  const weeks = weeksOf(Date.now());
  const driverBy = $derived(driverGroup(by));
  const week = (range: { from: string; to: string }) => ({
    queryKey: keys.usage(ws, { by: driverBy, ...range }),
    queryFn: async () =>
      body(
        await api.GET("/api/v1/w/{ws}/usage", { params: { path: { ws }, query: { group_by: driverBy, ...range } } }),
      ),
  });
  const lastWeek = createQuery(() => week(weeks.last));
  const weekBefore = createQuery(() => week(weeks.before));
  const driver = $derived(
    lastWeek.data && weekBefore.data ? driverOf(lastWeek.data, weekBefore.data, driverBy, loc) : undefined,
  );
</script>

<MonthBudget {ws} />
{#if driver}
  {@const to = hrefOf(driver.row, driverBy)}
  {@const rise = measureText(driver.rise, driver.measure, loc)}
  <div class="k-callout us-driver">
    <Icon name="info" />
    <p>
      {driver.measure === "cost"
        ? m.driverCost({ name: driver.row.name, rise })
        : m.driverCore({ name: driver.row.name, rise })}
    </p>
    {#if to}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
      <div class="acts"><a class="k-btn" href={to}>{m.driverOpen({ name: driver.row.name })}</a></div>
    {/if}
  </div>
{/if}
