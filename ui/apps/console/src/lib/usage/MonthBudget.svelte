<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- This month against its budgets, at the top of the Usage page whatever period the page shows: a warning for each
     budget that is passed or will be, then what the workspace spent, what it will have spent by the month's end, and
     its budget. A workspace without a budget has a line that leads to one. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { amountText, budgetsQuery, budgetStatusQuery, spentText, standing } from "#lib/usage/budgets.ts";
  import { usageKeys } from "#lib/usage/keys.ts";

  let { ws }: { ws: string } = $props();

  /** Each budget's month is a read of its own, so a workspace with very many has only the first of them checked. */
  const CHECKED = 50;
  const WARNINGS = 3;

  const client = useQueryClient();
  const budgets = createQuery(() => budgetsQuery(ws));
  const whole = $derived(budgets.data?.find((b) => b.scope.kind === "workspace"));
  const checked = $derived(
    [...(whole ? [whole] : []), ...(budgets.data ?? []).filter((b) => b !== whole)].slice(0, CHECKED),
  );
  // One query that sends them all: `createQueries` would add its code to every page of the console. A status that fails
  // leaves the others, and "Retry" sends all again.
  const ids = $derived(checked.map((b) => b.id));
  const states = createQuery(() => {
    const [space, of] = [ws, ids];
    return {
      queryKey: usageKeys.budgetStatuses(space, of),
      enabled: of.length > 0,
      queryFn: () => Promise.allSettled(of.map((id) => client.fetchQuery(budgetStatusQuery(space, id)))),
    };
  });
  const known = $derived(
    checked.flatMap((b, i) => {
      const s = states.data?.[i];
      return s?.status === "fulfilled" ? [{ b, s: s.value }] : [];
    }),
  );
  const failed = $derived(states.data?.find((s) => s.status === "rejected"));
  const month = $derived(known.find((k) => k.b === whole)?.s);
  const monthFailed = $derived(whole !== undefined && states.data?.[0]?.status === "rejected");

  const nf = $derived(new Intl.NumberFormat(locale(), { maximumFractionDigits: 0 }));
  // The server's days are UTC days.
  const day = $derived(new Intl.DateTimeFormat(locale(), { timeZone: "UTC", dateStyle: "medium" }));
  const warnings = $derived([
    ...known.filter(({ b, s }) => standing(b, s) === "over"),
    ...known.filter(({ b, s }) => standing(b, s) === "heading"),
  ]);
  const href = $derived(resolve("/(app)/w/[ws]/usage/budgets", { ws }));

  function warningText({ b, s }: (typeof known)[number]): string {
    const amount = amountText(b.amount, b.unit, nf);
    if (standing(b, s) === "over")
      return m.budgetOver({ name: b.name, spent: amountText(s.spent ?? 0, b.unit, nf), amount });
    const forecast = amountText(s.forecast ?? 0, b.unit, nf);
    return s.forecast_date
      ? m.budgetHeadingDay({ name: b.name, day: day.format(new Date(s.forecast_date)), forecast, amount })
      : m.budgetHeading({ name: b.name, forecast, amount });
  }
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- `href` is resolved above -->
{#if budgets.isError}
  <ErrorState read error={budgets.error} onRetry={() => budgets.refetch()} />
{:else if budgets.data}
  {#if warnings.length > 0}
    <div class="k-callout k-callout--warn us-warn">
      <Icon name="warn" />
      <ul>
        {#each warnings.slice(0, WARNINGS) as w (w.b.id)}<li>{warningText(w)}</li>{/each}
        {#if warnings.length > WARNINGS}<li>{m.budgetMore({ count: warnings.length - WARNINGS })}</li>{/if}
      </ul>
      <div class="acts"><a class="k-btn" {href}>{m.openBudgets()}</a></div>
    </div>
  {/if}
  {#if whole && !monthFailed}
    <dl class="us-month" aria-label={m.monthLabel()} aria-busy={!month}>
      <div>
        <dt>{m.monthSpent()}</dt>
        <dd>
          {#if month}{month.spent != null && month.state === "ok"
              ? spentText(month.spent, whole.unit, nf)
              : m.notKnown()}{:else}<span class="k-skel"></span>{/if}
        </dd>
      </div>
      <div>
        <dt>{m.monthExpected()}</dt>
        <dd>
          {#if month}{month.forecast != null && month.state === "ok"
              ? amountText(month.forecast, whole.unit, nf)
              : m.notKnown()}{:else}<span class="k-skel"></span>{/if}
        </dd>
      </div>
      <div>
        <dt>{m.monthBudget()}</dt>
        <dd>{amountText(whole.amount, whole.unit, nf)}</dd>
      </div>
    </dl>
  {:else if !whole}
    <p class="us-line">{m.noBudget()} <a {href}>{m.openBudgets()}</a></p>
  {/if}
  {#if failed}
    <ErrorState read error={failed.reason} onRetry={() => states.refetch()} />
  {/if}
  {#if budgets.data.length > CHECKED}
    <p class="us-line">{m.budgetsChecked({ count: CHECKED })}</p>
  {/if}
{/if}
