<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Usage, `/w/{ws}/usage` (the served `GET …/usage`): the totals of a period and one table grouped by person,
     agent, job, compute, team, cost tag or day; both choices live in the address. The server decides whose queries
     count and its `scope` says which. Compute hours, core hours and cost show where the answer has them, and a line
     says what is missing from them and why. -->
<script lang="ts">
  import "#lib/usage/usage.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import BudgetStops from "#lib/usage/BudgetStops.svelte";
  import { usageKeys as keys } from "#lib/usage/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import {
    GROUPS,
    groupWord,
    hourColumns,
    parseGroup,
    parseView,
    PERIODS,
    periodWord,
    rangeOf,
    rangeText,
    rowsOf,
    tagOf,
    timeText,
    tooOld,
    viewSearch,
    type View,
  } from "#lib/usage/model.ts";

  const PAGE = 50;

  const ws = $derived(page.params.ws ?? "");
  const view = $derived(parseView(page.url.searchParams));
  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const hf = $derived(new Intl.NumberFormat(loc, { maximumFractionDigits: 2 }));
  const list = $derived(new Intl.ListFormat(loc));
  // When a read finds the window closed (a refetch on focus a day later, say), it says so here, and the page turns
  // to the closed note: the server answers no team or tag view that starts more than 35 days back.
  let closedAt = $state(0);
  const old = $derived(tooOld(view, Math.max(closedAt, Date.now())));
  const usage = createQuery(() => ({
    queryKey: keys.usage(ws, view),
    enabled: !old,
    queryFn: async () => {
      const at = Date.now();
      if (tooOld(view, at)) {
        closedAt = at;
        throw new Error("the window has closed");
      }
      return body(
        await api.GET("/api/v1/w/{ws}/usage", {
          params: { path: { ws }, query: { group_by: view.by, ...rangeOf(view.period, at) } },
        }),
      );
    },
  }));
  // The tags to group by. Without them the page still works, so a failure here says nothing.
  const tags = createQuery(() => ({
    queryKey: keys.costTags(),
    queryFn: async () => body(await api.GET("/api/v1/org/cost-tags")),
  }));
  const groups = $derived.by(() => {
    const declared = [...(tags.data?.keys.map((k) => k.key) ?? []), ...(tags.data?.built_in ?? [])];
    const chosen = tagOf(view.by);
    return [...GROUPS, ...[...new Set(chosen ? [...declared, chosen] : declared)].map((k) => `tag:${k}` as const)];
  });
  const rows = $derived(rowsOf(usage.data?.groups ?? [], view.by, loc));
  // Back to the first rows whenever the view changes.
  let more = $state({ of: "", pages: 1 });
  const viewKey = $derived(`${ws} ${view.period} ${view.by}`);
  const shown = $derived(rows.slice(0, PAGE * (more.of === viewKey ? more.pages : 1)));

  /** A figure the server has no value for is a dash, never a zero. */
  const hoursText = (value: number | null | undefined) => (value == null ? "–" : hf.format(value));

  function choose(change: Partial<View>) {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved; the rule does not see through `+`
    void goto(resolve("/(app)/w/[ws]/usage", { ws }) + viewSearch({ ...view, ...change }), {
      replace: true,
      reset: false,
    });
  }
</script>

<svelte:head><title>{m.title()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro({ ws })}</p>
    </div>
    <div class="actions">
      <a class="k-btn" href={resolve("/(app)/w/[ws]/usage/budgets", { ws })}>{m.budgets()}</a>
    </div>
  </div>
  <BudgetStops {ws} />
  <div class="us-filters">
    <label class="us-filter">
      <span>{m.period()}</span>
      <select
        class="k-select"
        value={view.period}
        onchange={(e) => choose({ period: PERIODS.find((p) => p === e.currentTarget.value) ?? "30d" })}
      >
        {#each PERIODS as p (p)}<option value={p}>{periodWord(p)}</option>{/each}
      </select>
    </label>
    <label class="us-filter">
      <span>{m.groupBy()}</span>
      <select class="k-select" value={view.by} onchange={(e) => choose({ by: parseGroup(e.currentTarget.value) })}>
        {#each groups as g (g)}<option value={g}>{groupWord(g)}</option>{/each}
      </select>
    </label>
  </div>

  {#if old}
    <Empty title={m.tooOldTitle({ group: groupWord(view.by) })} body={m.tooOldBody()} icon="usage" />
  {:else if usage.isPending}
    <Loading lines={5} />
  {:else if usage.isError}
    <ErrorState read error={usage.error} onRetry={() => usage.refetch()} />
  {:else}
    {@const u = usage.data}
    {@const has = hourColumns(u)}
    {@const unmetered = new Set(u.not_metered_computes.map((c) => c.id))}
    <p class="us-line">
      {rangeText(u.from, u.to, loc)}. {u.scope === "workspace" ? m.scopeWorkspace() : m.scopeOwn()}
    </p>
    {#if u.totals.queries === 0 && !has.compute}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="usage" />
    {:else}
      <dl class="k-stats us-totals" aria-label={m.totalsLabel()}>
        <div>
          <dt>{m.queries()}</dt>
          <dd>{nf.format(u.totals.queries)}</dd>
        </div>
        <div>
          <dt>{m.time()}</dt>
          <dd>{timeText(u.totals.wall_ns, loc)}</dd>
        </div>
        <div>
          <dt>{m.cpuTime()}</dt>
          <dd>{timeText(u.totals.cpu_ns, loc)}</dd>
        </div>
        <div>
          <dt>{m.dataRead()}</dt>
          <dd>{dataBytes(u.totals.bytes_scanned, loc)}</dd>
        </div>
        {#if u.totals.compute_hours != null}
          <div>
            <dt>{m.computeHours()}</dt>
            <dd>{hf.format(u.totals.compute_hours)}</dd>
          </div>
        {/if}
        {#if u.totals.core_hours != null}
          <div>
            <dt>{m.coreHours()}</dt>
            <dd>{hf.format(u.totals.core_hours)}</dd>
          </div>
        {/if}
        {#if u.totals.cost != null}
          <div>
            <dt>{m.cost()}</dt>
            <dd>{nf.format(u.totals.cost)}</dd>
          </div>
        {/if}
      </dl>
      {#if u.basis !== "hours"}
        <p class="us-line">{m.noHours()}</p>
      {:else}
        <ul class="us-notes">
          {#if has.cost}<li>{m.costLine()}</li>{/if}
          {#if !u.is_final}<li>{m.notFinal()}</li>{/if}
          {#if u.cores_missing_sizes.length > 0}
            <li>{m.coresMissing({ sizes: list.format(u.cores_missing_sizes) })}</li>
          {/if}
          {#if u.cost_missing_sizes.length > 0}
            <li>{m.costMissing({ sizes: list.format(u.cost_missing_sizes) })}</li>
          {/if}
          {#if u.not_metered_computes.length > 0}
            <li>{m.notMeteredLine({ names: list.format(u.not_metered_computes.map((c) => c.name)) })}</li>
          {/if}
          {#if u.reported_by_computes.length > 0}
            <li>
              {m.reportedLine({ names: list.format(u.reported_by_computes.map((c) => m.reportedOne({ name: c.name, count: c.queries }))) })}
            </li>
          {/if}
          {#if view.by === "job"}
            <li>
              {u.job_attribution.task_kinds.length > 0
                ? m.jobHours({ kinds: list.format(u.job_attribution.task_kinds) })
                : m.jobNoHours()}
            </li>
          {/if}
        </ul>
      {/if}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.tableLabel({ group: groupWord(view.by) })}>
        <table class={["k-grid k-grid--cards", has.compute && "us-wide"]}>
          <thead>
            <tr>
              <th>{groupWord(view.by)}</th>
              <th class="num">{m.queries()}</th>
              <th class="num">{m.time()}</th>
              <th class="num">{m.cpuTime()}</th>
              <th class="num">{m.dataRead()}</th>
              {#if has.compute}<th class="num">{m.computeHours()}</th>{/if}
              {#if has.core}<th class="num">{m.coreHours()}</th>{/if}
              {#if has.cost}<th class="num">{m.cost()}</th>{/if}
            </tr>
          </thead>
          <tbody>
            {#each shown as r (r.key)}
              <tr>
                <td class="lead" data-label={groupWord(view.by)}>
                  <span class={r.known ? undefined : "muted"}>{r.name}</span>
                  {#if r.note}<br /><span class="muted">{r.note}</span>{/if}
                </td>
                <td class="num" data-label={m.queries()}>{nf.format(r.figures.queries)}</td>
                <td class="num" data-label={m.time()}>{timeText(r.figures.wall_ns, loc)}</td>
                <td class="num" data-label={m.cpuTime()}>{timeText(r.figures.cpu_ns, loc)}</td>
                <td class="num" data-label={m.dataRead()}>{dataBytes(r.figures.bytes_scanned, loc)}</td>
                {#if view.by === "compute" && has.compute && unmetered.has(r.figures.compute ?? "")}
                  <td class="num muted" colspan={1 + Number(has.core) + Number(has.cost)} data-label={m.computeHours()}>
                    {m.notMetered()}
                  </td>
                {:else}
                  {#if has.compute}
                    <td class="num" data-label={m.computeHours()}>{hoursText(r.figures.compute_hours)}</td>
                  {/if}
                  {#if has.core}
                    <td class="num" data-label={m.coreHours()}>{hoursText(r.figures.core_hours)}</td>
                  {/if}
                  {#if has.cost}
                    <td class="num" data-label={m.cost()}>{hoursText(r.figures.cost)}</td>
                  {/if}
                {/if}
              </tr>
            {/each}
          </tbody>
        </table>
        <div class="k-grid-foot">
          <span>{m.shownLine({ shown: nf.format(shown.length), total: nf.format(rows.length) })}</span>
          {#if shown.length < rows.length}
            <button
              class="k-btn k-btn--sm"
              onclick={() => (more = { of: viewKey, pages: (more.of === viewKey ? more.pages : 1) + 1 })}
            >
              {m.showMore()}
            </button>
          {/if}
        </div>
      </div>
      {#if u.truncated}<p class="us-line">{m.truncated({ shown: nf.format(u.groups.length) })}</p>{/if}
    {/if}
  {/if}
</div>
