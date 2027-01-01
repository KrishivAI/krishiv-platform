<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Usage, `/w/{ws}/usage` (the served `GET …/usage`): the totals of a period, one figure for each day as a chart,
     and one table grouped by person, agent, job, compute, team, cost tag or day. Period, group, figure and sort live in
     the address. The server decides whose queries count and its `scope` says which. Compute hours, core hours and cost
     show where the answer has them, and a line says what is missing from them and why. Above it all: this month
     against its budgets, and what grew most in the last week. -->
<script lang="ts">
  import "#lib/usage/usage.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { usageKeys as keys } from "#lib/usage/keys.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FilterRow from "#lib/ui/FilterRow.svelte";
  import LazyTable from "#lib/ui/LazyTable.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { parseSort, sortRows, type Sort, type TableColumn } from "#lib/ui/table.ts";
  import { forecastQuery } from "#lib/usage/forecast.ts";
  import {
    daysOf,
    figureOf,
    GROUPS,
    groupWord,
    hourColumns,
    measureOf,
    measuresOf,
    measureText,
    measureWord,
    parseGroup,
    parseMeasure,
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
    type GroupKey,
    type Measure,
    type Row,
    type UsageBody,
    type View,
  } from "#lib/usage/model.ts";
  import { csvName, csvOf, highest, shareOf } from "#lib/usage/trend.ts";

  const PAGE = 50;
  // With these two in its own code the page would weigh too much. They load beside it, together with its reads.
  const loadOverview = () => import("#lib/usage/Overview.svelte");
  // Read apart from the page: it brings the rules of the budgets, and the line shows only while one stops queries.
  const loadStops = () => import("#lib/usage/BudgetStops.svelte");
  const loadChart = () => import("#lib/usage/DayChart.svelte");

  const ws = $derived(page.params.ws ?? "");
  const view = $derived(parseView(shownUrl().searchParams));
  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const hf = $derived(new Intl.NumberFormat(loc, { maximumFractionDigits: 2 }));
  const list = $derived(new Intl.ListFormat(loc));
  // When a read finds the window closed (a refetch on focus a day later, say), it says so here, and the page turns
  // to the closed note: the server answers no team or tag view that starts more than 35 days back.
  let closedAt = $state(0);
  const old = $derived(tooOld(view, Math.max(closedAt, Date.now())));
  const read = (of: View) => ({
    queryKey: keys.usage(ws, of),
    enabled: !old,
    queryFn: async () => {
      const at = Date.now();
      if (tooOld(of, at)) {
        closedAt = at;
        throw new Error("the window has closed");
      }
      return body(
        await api.GET("/api/v1/w/{ws}/usage", {
          params: { path: { ws }, query: { group_by: of.by, ...rangeOf(of.period, at) } },
        }),
      );
    },
  });
  const usage = createQuery(() => {
    const of = view;
    const space = ws;
    return {
      ...read(of),
      // Another period keeps the old rows until its own are here; another group's rows would be read wrongly.
      placeholderData: (before: UsageBody | undefined, query?: { queryKey: readonly unknown[] }) =>
        query?.queryKey[1] === space && (query.queryKey[3] as View).by === of.by ? before : undefined,
    };
  });
  // The chart's figures. Grouped by day this is the same read, and it is sent once.
  const perDay = createQuery(() => read({ period: view.period, by: "day" }));
  // The month's expected cost, which only an admin may read. The page works without it, so a failure says nothing.
  const forecast = createQuery(() => ({ ...forecastQuery(ws), enabled: usage.data?.scope === "workspace" }));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const mayOpenAccess = $derived(caps.data?.menu.includes("access") ?? false);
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
  const chosen = $derived(parseMeasure(shownUrl().searchParams.get("measure")));
  const measure = $derived(usage.data ? measureOf(chosen, usage.data) : (chosen ?? "queries"));
  const measures = $derived(usage.data ? measuresOf(usage.data) : [measure]);
  const unmetered = $derived(new Set(usage.data?.not_metered_computes.map((c) => c.id)));

  // A compute's page is found by its name, and the name of a deleted one can be another's now: only one that is listed
  // has a link. The page works without them, so a failure says nothing.
  const computes = createQuery(() => computesQuery(ws));
  const computeNames = $derived(new Map(computes.data?.items.map((c) => [c.id, c.name])));

  /** "Other", free compute time and use that belongs to nobody have no place in an order: they stay last. */
  const special = (r: Row) => r.figures.kind !== "value";
  function figureText(r: Row, x: Measure): string | undefined {
    if (x === "compute" && view.by === "compute" && unmetered.has(r.figures.compute ?? "")) return m.notMetered();
    const value = figureOf(r.figures, x);
    return value === null ? undefined : measureText(value, x, loc);
  }
  function hrefOf(r: Row, by: GroupKey = view.by): string | undefined {
    if (!r.known || special(r)) return undefined;
    if (by === "person" && r.figures.person && r.figures.person_name && mayOpenAccess)
      return resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: r.figures.person });
    if (by === "job" && r.figures.job) return resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: r.figures.job });
    const compute = by === "compute" && computeNames.get(r.figures.compute ?? "");
    return compute ? resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute }) : undefined;
  }
  const max = $derived(highest(rows, measure));
  const percent = $derived(new Intl.NumberFormat(loc, { style: "percent" }));
  const columns = $derived<TableColumn<Row>[]>([
    {
      id: "name",
      name: groupWord(view.by),
      kind: "lead",
      show: "always",
      highFirst: view.by === "day",
      value: (r) => (special(r) ? undefined : view.by === "day" ? r.figures.day : r.name),
      cell: lead,
    },
    ...measures.map((x): TableColumn<Row> => ({
      id: x,
      name: measureWord(x),
      kind: "num",
      highFirst: true,
      wide: x !== measure && (x === "time" || x === "cpu"),
      value: (r) => (special(r) ? undefined : figureOf(r.figures, x)),
      text: (r) => figureText(r, x),
    })),
    // The chart already compares days.
    ...(view.by === "day"
      ? []
      : [
          {
            id: "share",
            name: m.share({ measure: measureWord(measure) }),
            kind: "data",
            wide: true,
            cell: share,
          } as const,
        ]),
  ]);
  // The page sorts all rows and then shows the first of them; the table alone would sort only the rows it is given.
  const complete = $derived(!usage.data?.truncated);
  const first = $derived<Sort>({
    id:
      view.by === "day"
        ? "name"
        : (view.by === "team" || tagOf(view.by)) && measures.includes("core")
          ? "core"
          : "queries",
    desc: true,
  });
  const sort = $derived(parseSort(shownUrl().searchParams, columns, { complete, server: false }) ?? first);
  // The search is over the rows that are here, and another view starts without it.
  let typed = $state({ of: "", text: "" });
  const search = $derived(typed.of === `${ws} ${view.by}` ? typed.text : "");
  const found = $derived.by(() => {
    const wanted = search.trim().toLocaleLowerCase(loc);
    return wanted ? rows.filter((r) => `${r.name} ${r.note}`.toLocaleLowerCase(loc).includes(wanted)) : rows;
  });
  const inOrder = (these: Row[]) =>
    complete
      ? sortRows(
          these,
          columns.find((c) => c.id === sort.id),
          sort.desc,
          loc,
        )
      : these;
  const sorted = $derived(inOrder(found));
  // Back to the first rows whenever the view changes.
  let more = $state({ of: "", pages: 1 });
  const viewKey = $derived(`${ws} ${view.period} ${view.by} ${search}`);
  const pages = $derived(more.of === viewKey ? more.pages : 1);
  const shown = $derived(sorted.slice(0, PAGE * pages));

  /** Every row of the answer, whatever the search shows: the file says nothing about a search. */
  function download() {
    if (!usage.data) return;
    const url = URL.createObjectURL(
      new Blob([csvOf(inOrder(rows), groupWord(view.by), usage.data)], { type: "text/csv;charset=utf-8" }),
    );
    const a = document.createElement("a");
    a.href = url;
    a.download = csvName(ws, view.by, usage.data);
    a.click();
    URL.revokeObjectURL(url);
  }

  /** Another group has other columns to sort by, so its order starts afresh; the period and the figure keep it. */
  function choose(change: Partial<View>, figure = chosen) {
    const next = { ...view, ...change };
    const order = next.by === view.by ? shownUrl().searchParams.get("sort") : null;
    let search = viewSearch(next, figure);
    if (order) search += `${search ? "&" : "?"}sort=${encodeURIComponent(order)}`;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved; the rule does not see through `+`
    void goto(resolve("/(app)/w/[ws]/usage", { ws }) + search, { replace: true, reset: false });
  }
</script>

{#snippet lead(r: Row)}
  {@const to = hrefOf(r)}
  {#if to}
    <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved in `hrefOf` -->
    <a class="k-row-link" href={to}>{r.name}</a>
  {:else}
    <span class={r.known ? undefined : "muted"}>{r.name}</span>
  {/if}
  {#if r.note}<div class="muted">{r.note}</div>{/if}
{/snippet}

{#snippet share(r: Row)}
  {@const part = shareOf(r, measure, max)}
  {#if part !== undefined}
    {@const text = percent.format(part / 100)}
    <span class="us-share">
      <progress
        class="k-bar"
        max="100"
        value={part}
        aria-label={m.shareOf({ name: r.name, percent: text, measure: measureWord(measure) })}
      ></progress>
      <span>{text}</span>
    </span>
  {/if}
{/snippet}

{#snippet filters()}
  <FilterRow
    label={m.filterRows()}
    searchLabel={m.searchName()}
    bind:search={() => search, (text) => (typed = { of: `${ws} ${view.by}`, text })}
  />
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead title={m.title()} help={m.help()}>
    {#snippet actions()}
      <a class="k-btn" href={resolve("/(app)/w/[ws]/usage/budgets", { ws })}>{m.budgets()}</a>
      <button
        class="k-btn"
        type="button"
        title={m.downloadHelp()}
        disabled={old || !usage.data || usage.isPlaceholderData || rows.length === 0}
        onclick={download}
      >
        {m.download()}
      </button>
    {/snippet}
  </PageHead>
  <Lazy load={loadStops}>
    {#snippet children(BudgetStops)}<BudgetStops {ws} />{/snippet}
  </Lazy>
  <Lazy load={loadOverview} loading={Loading}>
    {#snippet children(Overview)}<Overview {ws} by={view.by} {hrefOf} />{/snippet}
  </Lazy>
  <div class="us-filters">
    <label class="us-filter">
      <span>{m.period()}</span>
      <span class="k-select-wrap">
        <select
          class="k-select"
          value={view.period}
          onchange={(e) => choose({ period: PERIODS.find((p) => p === e.currentTarget.value) ?? "30d" })}
        >
          {#each PERIODS as p (p)}<option value={p}>{periodWord(p)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="us-filter">
      <span>{m.groupBy()}</span>
      <span class="k-select-wrap">
        <select class="k-select" value={view.by} onchange={(e) => choose({ by: parseGroup(e.currentTarget.value) })}>
          {#each groups as g (g)}<option value={g}>{groupWord(g)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </label>
    <label class="us-filter">
      <span>{m.measure()}</span>
      <span class="k-select-wrap">
        <select class="k-select" value={measure} onchange={(e) => choose({}, parseMeasure(e.currentTarget.value))}>
          {#each measures as x (x)}<option value={x}>{measureWord(x)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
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
    <p class="us-line">
      {rangeText(u.from, u.to, loc)}. {u.scope === "workspace" ? m.scopeWorkspace() : m.scopeOwn()}
    </p>
    {@const f = u.scope === "workspace" ? forecast.data : undefined}
    {#snippet expected()}
      {#if f?.expected != null}
        <p class="us-expected">{m.expected({ amount: nf.format(f.expected) })}</p>
        <p class="us-line">{m.expectedHow({ days: nf.format(f.pace_days ?? 7) })}</p>
      {:else if f?.reason === "no_rate"}
        <p class="us-line">{m.expectedNoRate({ sizes: list.format(f.cost_missing_sizes) })}</p>
      {/if}
    {/snippet}
    {#if u.totals.queries === 0 && !has.compute}
      <Empty title={m.emptyTitle()} body={m.emptyBody()} icon="usage" />
      {@render expected()}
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
          {#if has.cost && u.cost_missing_sizes.length > 0}
            <li>{m.costMissing({ sizes: list.format(u.cost_missing_sizes) })}</li>
          {/if}
          {#if u.not_metered_computes.length > 0}
            <li>{m.notMeteredLine({ names: list.format(u.not_metered_computes.map((c) => c.name)) })}</li>
          {/if}
          {#if u.reported_by_computes.length > 0}
            <li>
              {m.reportedLine({
                names: list.format(
                  u.reported_by_computes.map((c) => m.reportedOne({ name: c.name, count: c.queries })),
                ),
              })}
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
      {@render expected()}
      <div class="us-days">
        <Lazy load={loadChart} loading={Loading}>
          {#snippet children(DayChart)}
            {#if perDay.data}
              <DayChart days={daysOf(perDay.data, measure)} {measure} />
            {:else if perDay.isError}
              <div class="us-day" role="group" aria-label={m.chartError()}>
                <ErrorState read error={perDay.error} onRetry={() => perDay.refetch()} />
              </div>
            {:else}
              <Loading lines={3} />
            {/if}
          {/snippet}
        </Lazy>
      </div>
      <div class="us-table" data-at={measures.indexOf(measure) + 2}>
        <LazyTable
          label={m.tableLabel({ group: groupWord(view.by) })}
          list={{
            rows: shown,
            complete,
            loading: usage.isPlaceholderData,
            more: shown.length < sorted.length ? () => (more = { of: viewKey, pages: pages + 1 }) : undefined,
          }}
          key={(r) => r.key}
          {columns}
          {first}
          filters={view.by === "day" ? undefined : filters}
          clearFilters={search ? () => (typed = { of: "", text: "" }) : undefined}
        >
          {#snippet empty()}<Empty title={m.emptyTitle()} body={m.emptyBody()} icon="usage" />{/snippet}
        </LazyTable>
      </div>
      {#if u.truncated}<p class="us-line">{m.truncated({ shown: nf.format(u.groups.length) })}</p>{/if}
    {/if}
  {/if}
</div>
