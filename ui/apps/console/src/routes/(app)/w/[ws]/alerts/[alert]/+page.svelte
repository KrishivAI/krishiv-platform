<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One alert: its state, its condition in a sentence, the text it runs, and its evaluations. -->
<script lang="ts">
  import "#lib/alerts/alerts.css";
  import "#lib/queries/queries.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { readAlert, type AlertObject } from "#lib/alerts/document.ts";
  import Evaluations from "#lib/alerts/Evaluations.svelte";
  import NotScheduled from "#lib/alerts/NotScheduled.svelte";
  import QueryCopy from "#lib/alerts/QueryCopy.svelte";
  import { alertKey, alertsKey, evaluateAlert, liveAlertQuery, removeAlert, setEnabled } from "#lib/alerts/queries.ts";
  import { alertView, stateView } from "#lib/alerts/state.ts";
  import {
    conditionText,
    everyText,
    holdText,
    noDataText,
    numberText,
    parametersText,
    whyText,
  } from "#lib/alerts/text.ts";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { badgeClass } from "#lib/computes/model.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as list from "#lib/i18n/gen/alerts.ts";
  import * as m from "#lib/i18n/gen/alerts-detail.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { startedText } from "#lib/queries/model.ts";
  import { may } from "#lib/rights.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ShareActions from "#lib/share/ShareActions.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.alert ?? "");
  const client = useQueryClient();
  const alert = createQuery(() => liveAlertQuery(ws, id));
  const me = createQuery(() => meQuery());
  const a = $derived(alert.data);
  const doc = $derived(a ? readAlert(a.document) : undefined);
  const title = $derived(a && doc ? doc.title || a.name : "");
  const view = $derived(a ? alertView(a) : undefined);
  const runsAsMe = $derived(a?.run_as.kind === "person" && a.run_as.id === me.data?.id);
  const runAs = $derived(runsAsMe ? list.you() : (a?.run_as.name ?? ""));
  const missing = $derived(alert.error instanceof ApiError && alert.error.status === 404);
  const at = (iso: string): string => startedText(iso, Date.now(), locale());

  /** Somebody else changed the alert first: it is read again, and the page says so instead of an error. */
  let moved = $state(false);
  let deleting = $state(false);
  async function stale(err: unknown): Promise<void> {
    if (!(err instanceof ApiError && err.status === 412)) return;
    moved = true;
    deleting = false;
    await alert.refetch();
  }
  const refused = (err: unknown): boolean => err !== null && !(err instanceof ApiError && err.status === 412);

  const turn = createMutation(() => ({
    mutationFn: (o: { at: AlertObject; on: boolean }) => setEnabled(ws, o.at, o.on),
    onMutate: () => (moved = false),
    // Cached under the alert that was turned, which is not the page's once the route moved on.
    onSuccess: (saved, o) => {
      client.setQueryData(alertKey(ws, o.at.id), saved);
      void client.invalidateQueries({ queryKey: [...alertsKey(ws), "list"] });
    },
    onError: stale,
  }));
  const remove = createMutation(() => ({
    mutationFn: (o: AlertObject) => removeAlert(ws, o),
    onMutate: () => (moved = false),
    onSuccess: async () => {
      void client.invalidateQueries({ queryKey: [...alertsKey(ws), "list"] });
      await goto(resolve("/(app)/w/[ws]/alerts", { ws }));
    },
    onError: async (err) => {
      deleting = false;
      await stale(err);
    },
  }));
  // The alert evaluated travels with the result, which is shown on that alert's page only.
  const evaluate = createMutation(() => ({ mutationFn: (alert: string) => evaluateAlert(ws, alert) }));
  const evaluated = $derived(evaluate.variables === id);
  const busy = $derived(turn.isPending || remove.isPending);
</script>

<svelte:head><title>{title || list.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/alerts", { ws })}>{list.title()}</a>
  </nav>
  {#if missing}
    <Empty title={list.notFoundTitle()} body={list.notFoundBody()} icon="search" />
  {:else if alert.isError && !a}
    <ErrorState read error={alert.error} onRetry={() => alert.refetch()} />
  {:else if !a || !doc || !view}
    <Loading lines={6} />
  {:else}
    <div class="k-page-head">
      <div class="row">
        <h1>{title}</h1>
        <span class={badgeClass(view.tone)}>{view.word}</span>
      </div>
      <div class="actions">
        <button class="k-btn" disabled={evaluate.isPending} onclick={() => evaluate.mutate(id)}>
          {m.evaluateNow()}
        </button>
        {#if a.enabled && may(a, "WRITE")}
          <button class="k-btn" disabled={busy} onclick={() => turn.mutate({ at: a, on: false })}>{m.turnOff()}</button>
        {:else if !a.enabled && runsAsMe && may(a, "WRITE")}
          <button class="k-btn" disabled={busy} onclick={() => turn.mutate({ at: a, on: true })}>{m.turnOn()}</button>
        {/if}
        {#if may(a, "WRITE")}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/alerts/[alert]/edit", { ws, alert: id })}>{m.edit()}</a>
        {/if}
        <ShareActions {ws} object={`alert/${id}`} name={title} />
        {#if may(a, "MANAGE")}
          <button class="k-btn k-btn--danger" disabled={busy} onclick={() => (deleting = true)}>{m.remove()}</button>
        {/if}
      </div>
    </div>

    <div class="al-stack">
      <NotScheduled />
      {#if moved}<p class="k-callout k-callout--warn" role="alert">{m.movedOn()}</p>{/if}
      {#if refused(turn.error)}<ErrorState error={turn.error} />{/if}
      {#if refused(remove.error)}<ErrorState error={remove.error} />{/if}
      {#if evaluated && evaluate.isError}<ErrorState error={evaluate.error} />{/if}
      {#if evaluated && evaluate.data}
        {@const e = evaluate.data}
        <div class="k-callout al-text" role="status">
          <p><strong>{m.nowTitle({ state: stateView(e.state).word })}</strong></p>
          <p>
            {#if e.observed != null}{m.nowObserved({ value: numberText(e.observed, locale()) })}{/if}
            {#if e.error_class}{whyText(e.error_class)}.{/if}
            {m.nowAside()}
          </p>
        </div>
      {/if}
      {#if !a.enabled && me.data}
        <p class="k-callout">{runsAsMe ? m.offMine() : m.offOther({ who: runAs })}</p>
      {/if}

      <section class="k-panel" aria-labelledby="al-condition">
        <div class="k-panel-head"><h2 id="al-condition">{m.conditionTitle()}</h2></div>
        <div class="k-panel-body al-stack">
          {#if doc.condition}<p>{conditionText(doc.condition, locale())}</p>{/if}
          <dl class="qy-dl">
            <dt>{m.factSchedule()}</dt>
            <dd>{everyText(doc.everyMinutes)}</dd>
            <dt>{m.factHold()}</dt>
            <dd>{holdText(doc.forSeconds, locale())}</dd>
            {#if doc.condition?.type === "threshold"}
              <dt>{m.factNoData()}</dt>
              <dd>{noDataText(doc.onNoData)}</dd>
            {/if}
            <dt>{m.factSince()}</dt>
            <dd>{at(a.state_since)}</dd>
            <dt>{m.factEvaluated()}</dt>
            <dd>{a.last_evaluated_at ? at(a.last_evaluated_at) : m.noneYet()}</dd>
            <dt>{m.factRunAs()}</dt>
            <dd>{runAs}</dd>
            {#if Object.keys(doc.parameters).length > 0}
              <dt>{m.factParameters()}</dt>
              <dd class="mono">{parametersText(doc.parameters)}</dd>
            {/if}
            {#if doc.dashboard}
              <dt>{m.factPanel()}</dt>
              <dd>{m.panelOf({ dashboard: doc.dashboard })}</dd>
            {/if}
          </dl>
        </div>
      </section>

      <QueryCopy
        {ws}
        name={doc.query}
        version={a.saved_query_version}
        changed={a.query_changed}
        every={doc.everyMinutes}
      />
      <Evaluations {ws} alert={id} live={a.enabled} />
    </div>

    <Confirm
      bind:open={deleting}
      title={m.deleteTitle({ title })}
      action={m.remove()}
      danger
      busy={remove.isPending}
      onconfirm={() => remove.mutate(a)}
    >
      <p>{m.deleteBody()}</p>
    </Confirm>
  {/if}
</div>
