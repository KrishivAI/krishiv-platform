<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One budget, `/w/{ws}/usage/budgets/{budget}`: what is used of it, what happens when it is used up, and what
     happened this month and the last. Change is the main button; Delete is at the end and asks first. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, ifMatch } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { joined } from "#lib/settings/joined.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { type Budget, budgetsQuery, budgetStatusQuery, percentOf, standing } from "#lib/usage/budget-queries.ts";
  import { alertText, incompleteText, scopeText, spentText } from "#lib/usage/budgets.ts";
  import { usageKeys } from "#lib/usage/keys.ts";
  import { monthText } from "#lib/usage/model.ts";
  import Spent from "#lib/usage/Spent.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.budget ?? "");
  const client = useQueryClient();
  const budgets = createQuery(() => budgetsQuery(ws));
  const b = $derived(budgets.data?.find((one) => one.id === id));
  const status = createQuery(() => ({ ...budgetStatusQuery(ws, id), enabled: b !== undefined }));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const mayChange = $derived(caps.data?.create.includes("budget") ?? false);
  const forbidden = $derived(budgets.error instanceof ApiError && budgets.error.status === 403);
  const back = $derived({ href: resolve("/(app)/w/[ws]/usage", { ws }), label: m.back() });

  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const list = $derived(new Intl.ListFormat(loc));
  const day = $derived(new Intl.DateTimeFormat(loc, { day: "numeric", month: "long", timeZone: "UTC" }));
  const moment = $derived(
    new Intl.DateTimeFormat(loc, {
      day: "numeric",
      month: "long",
      hour: "2-digit",
      minute: "2-digit",
      timeZone: "UTC",
    }),
  );

  const s = $derived(status.data);
  const how = $derived(b && s ? standing(b, s) : undefined);
  const spent = $derived.by(() => {
    if (!b || s?.spent == null || how === "incomplete") return undefined;
    const percent = percentOf(s.spent, b.amount);
    const of = { amount: nf.format(b.amount), month: monthText(`${s.month}-01`, loc) };
    return {
      n: nf.format(s.spent),
      text: b.unit === "cost" ? m.ofCost(of) : m.ofHours(of),
      percent,
      label: m.percentUsed({ n: percent }),
      over: how === "over",
    };
  });
  /** What needs a look, first in short and then what was done about it. */
  const warning = $derived.by((): { title: string; lines: string[] } | undefined => {
    if (b?.scope_state === "deleted") return { title: m.deletedNote(), lines: [] };
    if (b?.scope_state === "not_declared") return { title: m.undeclaredNote(), lines: [] };
    if (!s) return undefined;
    if (how === "incomplete") return { title: incompleteText(s, list), lines: [] };
    if (how === "heading") {
      const on = s.forecast_date;
      return { title: on ? m.headingOn({ day: day.format(new Date(on)) }) : m.heading(), lines: [] };
    }
    if (how !== "over") return undefined;
    const time = (at: string) => moment.format(new Date(at));
    const lines: string[] = [];
    if (s.stopping_since) lines.push(m.stoppingSince({ time: time(s.stopping_since) }));
    if (s.cancelled > 0 && s.last_cancel_at)
      lines.push(m.stoppedCount({ count: s.cancelled, time: time(s.last_cancel_at) }));
    if (s.failed > 0) lines.push(m.stopFailed({ count: s.failed }));
    if (s.not_cancellable > 0) lines.push(m.stopLoads({ count: s.not_cancellable }));
    if (s.without_statement > 0) lines.push(m.stopUnknown({ count: s.without_statement }));
    if (s.no_progress.length > 0) lines.push(m.stopNoProgress({ computes: list.format(s.no_progress) }));
    return { title: m.usedUpTitle(), lines };
  });
  const alertsLine = $derived.by(() => {
    if (!b) return "";
    const percent = new Intl.NumberFormat(loc, { style: "percent" });
    const at = m.atPercent({ list: list.format(b.thresholds.map((t) => percent.format(t / 100))) });
    return joined([at, b.forecast ? m.alsoForecast() : "", b.anomaly ? m.alsoAnomaly() : ""]);
  });
  const happened = $derived([...(s?.alerts ?? [])].sort((x, y) => y.at.localeCompare(x.at)));
  const alertName = (a: (typeof happened)[number]) =>
    a.month === s?.month
      ? alertText(a, day)
      : m.alertOfMonth({ alert: alertText(a, day), month: monthText(`${a.month}-01`, loc) });

  const budgetWindow = () => import("#lib/usage/BudgetWindow.svelte");
  const confirm = () => import("#lib/computes/Confirm.svelte");
  let changing = $state(false);
  let asked = $state(false);
  let asking = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async ({ id: budget, version }: Budget) => {
      try {
        await api.DELETE("/api/v1/w/{ws}/budgets/{budget}", {
          params: { path: { ws, budget }, header: ifMatch(version) },
        });
      } catch (error) {
        // Someone else deleted it already: it is gone, as was asked.
        if (!(error instanceof ApiError && error.status === 404)) throw error;
      }
    },
    onSuccess: async (_: void, gone: Budget) => {
      if (id === gone.id) await goto(resolve("/(app)/w/[ws]/usage", { ws }));
    },
    onSettled: () => {
      asking = false;
      return client.invalidateQueries({ queryKey: usageKeys.budgets(ws) });
    },
  }));
  const stale = $derived(remove.error instanceof ApiError && remove.error.status === 412);
</script>

<svelte:head>
  <title>{b?.name ?? m.title()} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>

{#snippet actions()}
  <button type="button" class="k-btn k-btn--primary" onclick={() => (changing = true)}>{m.change()}</button>
{/snippet}
{#snippet erase()}
  <button
    type="button"
    class="k-btn k-btn--ghost"
    onclick={() => {
      remove.reset();
      asked = asking = true;
    }}
  >
    {m.remove()}
  </button>
{/snippet}

<div class="k-page">
  <PageHead
    title={b?.name ?? m.title()}
    {back}
    lead={b && scopeText(b) !== b.name ? scopeText(b) : undefined}
    help={m.help()}
    bar
    actions={b && mayChange ? actions : undefined}
  />

  {#if forbidden}
    <Empty title={m.forbiddenTitle()} body={m.forbiddenBody()} icon="lock" />
  {:else if budgets.isLoadingError}
    <ErrorState read error={budgets.error} onRetry={() => budgets.refetch()} />
  {:else if !budgets.data}
    <Loading lines={4} />
  {:else if !b}
    <Empty title={m.missingTitle()} body={m.missingBody()} icon="usage" />
  {:else}
    {#if remove.isError}
      <ErrorState error={remove.error} title={m.deleteFailed()} detail={stale ? m.deletedMeanwhile() : undefined} />
    {/if}
    {#if spent}<Spent {...spent} />
    {:else if status.isPending}<Loading lines={1} />
    {:else if status.isLoadingError}
      <ErrorState error={status.error} title={m.unread()} onRetry={() => status.refetch()} />
    {/if}
    <ul class="k-list k-list--facts facts" aria-label={b.name}>
      {#if warning}<ListRow
          icon="warn"
          tone="warn"
          name={warning.title}
          line={warning.lines.join(" ") || undefined}
        />{/if}
      <ListRow
        icon="pause"
        name={m.whenUsed()}
        line={b.on_exceeded === "cancel_queries" ? m.whenStops() : m.whenKeeps()}
      />
      <ListRow icon="bell" name={m.alertsRow()} line={alertsLine} />
      <!-- An amount that is already passed says nothing about the end of the month. -->
      {#if s && how !== "incomplete" && (s.forecast == null || s.forecast >= (s.spent ?? 0))}
        <ListRow
          icon="hist"
          name={m.byEnd()}
          line={s.forecast == null ? m.aboutNone() : m.about({ amount: spentText(s.forecast, b.unit, nf) })}
        />
      {/if}
      {#if mayChange}<ListRow icon="erase" name={m.deleteRow()} line={m.deleteBody()} end={erase} />{/if}
    </ul>

    {#if happened.length > 0}
      <section class="k-part" aria-labelledby="happened">
        <h2 id="happened">{m.happened()}</h2>
        <ul class="k-list k-list--facts" aria-labelledby="happened">
          {#each happened as a, i (i)}
            <ListRow icon="bell" name={alertName(a)} end={day.format(new Date(a.at))} />
          {/each}
        </ul>
      </section>
    {/if}
  {/if}
</div>

{#if changing && b}
  <Lazy load={budgetWindow}>
    {#snippet children(BudgetWindow)}<BudgetWindow {ws} budget={b} onclose={() => (changing = false)} />{/snippet}
  </Lazy>
{/if}
{#if asked && b}
  <Lazy load={confirm}>
    {#snippet children(Confirm)}
      <Confirm
        bind:open={asking}
        title={m.deleteTitle({ name: b.name })}
        action={m.remove()}
        danger
        busy={remove.isPending}
        onconfirm={() => remove.mutate(b)}
      >
        <p>{m.deleteBody()}</p>
      </Confirm>
    {/snippet}
  </Lazy>
{/if}

<style>
  .facts {
    margin-top: var(--space-4);
  }
</style>
