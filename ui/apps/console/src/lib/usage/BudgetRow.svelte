<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One budget as a row group of the table on the Budgets page: what it counts, what it used, its forecast and its
     state, with a menu to edit or delete it for who may change it. More rows say what it stops while it stops queries,
     and show its alerts on request. Each budget reads its own status, so a slow or failed one leaves the others alone. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/budgets.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import BudgetForm from "./BudgetForm.svelte";
  import {
    alertText,
    amountText,
    type Budget,
    budgetStatusQuery,
    deleteBudget,
    percentOf,
    refusal,
    scopeText,
    spentText,
    standing,
  } from "./budgets.ts";
  import { usageKeys } from "./keys.ts";

  let {
    ws,
    budget: b,
    canChange,
    ondeleted,
  }: { ws: string; budget: Budget; canChange: boolean; ondeleted: () => void } = $props();

  const client = useQueryClient();
  const status = createQuery(() => budgetStatusQuery(ws, b.id));
  const nf = $derived(new Intl.NumberFormat(locale()));
  const list = $derived(new Intl.ListFormat(locale()));
  // A budget's month and its days are in UTC, whatever the reader's time zone.
  const day = $derived(new Intl.DateTimeFormat(locale(), { timeZone: "UTC", dateStyle: "medium" }));
  const month = $derived(new Intl.DateTimeFormat(locale(), { timeZone: "UTC", month: "long", year: "numeric" }));
  const time = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: "UTC", dateStyle: "medium", timeStyle: "short" }),
  );
  const monthOf = (of: string) => month.format(new Date(`${of}-01T00:00:00Z`));
  // The column says "this month": a status of another month (read before midnight UTC of its last day, say) names it.
  const thisMonth = () => new Date().toISOString().slice(0, 7);
  const badge = { over: "k-badge--err", heading: "k-badge--warn", under: "k-badge--ok", incomplete: "k-badge--warn" };
  const word = { over: m.over, heading: m.heading, under: m.under, incomplete: m.incomplete };

  const alertsId = $props.id();
  const columns = $derived(canChange ? 5 : 4);
  const alerts = $derived(status.data?.alerts.length ?? 0);
  let editing = $state(false);
  let asking = $state(false);
  let open = $state(false);
  let acts: HTMLElement | undefined = $state();

  /** A press anywhere on the row does what its Alerts button does; that button is the way by keyboard. */
  function press(e: MouseEvent) {
    if (alerts === 0 || (e.target as Element).closest("button, a, dialog, [role=menu]")) return;
    // Text being selected is not a press.
    if (getSelection()?.isCollapsed === false) return;
    open = !open;
  }

  async function closeForm() {
    editing = false;
    await tick();
    acts?.querySelector("button")?.focus();
  }

  const remove = createMutation(() => ({
    mutationFn: async () => {
      try {
        await deleteBudget(ws, b);
      } catch (e) {
        // Gone already is what was asked for.
        if (!(e instanceof ApiError && e.status === 404)) throw e;
      }
    },
    onSettled: async (_data, error) => {
      asking = false;
      // The dialog gives the focus back to this row's menu when it closes, so the page takes it after that.
      await tick();
      if (!error) ondeleted();
      return client.invalidateQueries({ queryKey: usageKeys.budgets(ws) });
    },
  }));
  const refused = $derived(remove.isError ? refusal(remove.error, b.name) : undefined);
</script>

<tbody aria-label={b.name}>
  {#if editing}
    <tr><td class="bu-edit" colspan={columns}><BudgetForm {ws} budget={b} onclose={closeForm} /></td></tr>
  {:else}
    <tr class:bu-press={alerts > 0} onclick={press}>
      <td class="lead bu-name">
        <strong>{b.name}</strong>
        <span class="bu-quiet">
          {scopeText(b)}
          {#if b.scope_state === "deleted"}<span class="k-badge k-badge--nodot">{m.deletedScope()}</span>{/if}
          {#if b.scope_state === "not_declared"}<span class="k-badge k-badge--nodot">{m.undeclared()}</span>{/if}
        </span>
        {#if b.scope_state === "deleted"}<span class="bu-quiet">{m.deletedScopeNote()}</span>{/if}
        {#if b.scope_state === "not_declared"}<span class="bu-quiet">{m.undeclaredNote()}</span>{/if}
        {#if b.on_exceeded === "cancel_queries"}<span class="bu-quiet">{m.stopsNote()}</span>{/if}
      </td>
      {#if status.isPending}
        <td class="bu-wait" colspan="3"><Loading lines={1} /></td>
      {:else if status.isError}
        <td class="bu-wait" colspan="3">
          <ErrorState read error={status.error} onRetry={() => status.refetch()} />
        </td>
      {:else}
        {@const s = status.data}
        {@const at = standing(b, s)}
        <td class="bu-used" data-label={m.used()}>
          <div>
            {#if at === "incomplete" || s.spent == null}
              <span>{m.amountIs({ amount: amountText(b.amount, b.unit, nf) })}</span>
              <span class="bu-quiet">
                {#if s.cores_missing_sizes.length > 0}
                  {m.noCores({ sizes: list.format(s.cores_missing_sizes) })}
                {:else if s.cost_missing_sizes.length > 0}
                  {m.noRates({ sizes: list.format(s.cost_missing_sizes) })}
                {:else}
                  {m.unknownWhy()}
                {/if}
              </span>
            {:else}
              {@const percent = percentOf(s.spent, b.amount)}
              <span class="bu-bar">
                <progress
                  class="k-bar"
                  max="100"
                  value={Math.min(percent, 100)}
                  aria-label={m.barLabel({ name: b.name })}
                ></progress>
                <span>{m.percent({ n: nf.format(percent) })}</span>
              </span>
              <span class="bu-quiet">
                {m.spentOf({
                  spent: s.spent > 0 ? nf.format(s.spent) : spentText(0, b.unit, nf),
                  amount: amountText(b.amount, b.unit, nf),
                })}
              </span>
            {/if}
            {#if s.month !== thisMonth()}<span class="bu-quiet">{monthOf(s.month)}</span>{/if}
          </div>
        </td>
        <td class="bu-forecast" data-label={m.forecastColumn()}>
          <div>
            {#if at === "incomplete" || s.spent == null}
              <span aria-hidden="true">–</span><span class="sr-only">{m.incomplete()}</span>
            {:else if s.forecast == null}
              <span class="bu-quiet">{m.forecastNone()}</span>
            {:else}
              <span>{amountText(s.forecast, b.unit, nf)}</span>
              {#if s.forecast_date}
                <span class="bu-quiet">{m.forecastDate({ day: day.format(new Date(s.forecast_date)) })}</span>
              {/if}
            {/if}
          </div>
        </td>
        <td data-label={m.state()}>
          <div class="bu-state">
            <span class="k-badge {badge[at]}">{word[at]()}</span>
            {#if s.alerts.length > 0}
              <button
                type="button"
                class="k-btn k-btn--sm"
                aria-expanded={open}
                aria-controls={open ? alertsId : undefined}
                aria-label={m.alertsNamed({ n: nf.format(s.alerts.length), name: b.name })}
                onclick={() => (open = !open)}
              >
                {m.alertsCount({ n: nf.format(s.alerts.length) })}
              </button>
            {/if}
          </div>
        </td>
      {/if}
      {#if canChange}
        <td class="bu-end">
          <div class="bu-acts" bind:this={acts}>
            <MoreMenu name={b.name}>
              {#snippet items(close)}
                <button
                  type="button"
                  role="menuitem"
                  onclick={() => {
                    close();
                    remove.reset();
                    editing = true;
                  }}
                >
                  {m.edit()}
                </button>
                <button
                  type="button"
                  role="menuitem"
                  class="danger"
                  onclick={() => {
                    close();
                    remove.reset();
                    asking = true;
                  }}
                >
                  {m.remove()}
                </button>
              {/snippet}
            </MoreMenu>
          </div>
          <Confirm
            bind:open={asking}
            title={m.deleteTitle({ name: b.name })}
            action={m.remove()}
            danger
            busy={remove.isPending}
            onconfirm={() => remove.mutate()}
          >
            <p>{m.deleteBody()}</p>
          </Confirm>
        </td>
      {/if}
    </tr>
    {#if remove.isError}
      <tr>
        <td class="bu-wait" colspan={columns}>
          {#if refused}
            <p class="k-field-msg" role="alert">{refused.text}</p>
          {:else}
            <ErrorState error={remove.error} title={m.deleteFailed()} />
          {/if}
        </td>
      </tr>
    {/if}
    {#if status.data?.stopping_since}
      {@const s = status.data}
      <tr>
        <td class="bu-wait" colspan={columns}>
          <div class="k-callout k-callout--warn">
            <Icon name="warn" />
            <div>
              <p>{m.stoppingSince({ time: time.format(new Date(status.data.stopping_since)) })}</p>
              {#if s.cancelled > 0}<p>{m.stoppedCount({ n: nf.format(s.cancelled) })}</p>{/if}
              {#if s.last_cancel_at}<p>{m.stoppedLast({ time: time.format(new Date(s.last_cancel_at)) })}</p>{/if}
              {#if s.failed > 0}<p>{m.stopFailed({ n: nf.format(s.failed) })}</p>{/if}
              {#if s.not_cancellable > 0}<p>{m.stopLoads({ n: nf.format(s.not_cancellable) })}</p>{/if}
              {#if s.without_statement > 0}<p>{m.stopUnknown({ n: nf.format(s.without_statement) })}</p>{/if}
              {#if s.no_progress.length > 0}
                <p>{m.stopNoProgress({ computes: list.format(s.no_progress) })}</p>
              {/if}
            </div>
          </div>
        </td>
      </tr>
    {/if}
    {#if open && status.data && status.data.alerts.length > 0}
      {@const s = status.data}
      <tr id={alertsId}>
        <td class="bu-wait" colspan={columns}>
          <ul class="bu-alerts" aria-label={m.alertsOf({ name: b.name })}>
            {#each s.alerts as a, i (i)}
              <li>
                <time datetime={a.at}>{day.format(new Date(a.at))}</time>
                <span>
                  {a.month === s.month
                    ? alertText(a, day)
                    : m.alertOfMonth({ alert: alertText(a, day), month: monthOf(a.month) })}
                </span>
              </li>
            {/each}
          </ul>
        </td>
      </tr>
    {/if}
  {/if}
</tbody>
