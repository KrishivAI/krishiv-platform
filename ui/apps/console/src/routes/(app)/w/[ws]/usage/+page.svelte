<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Usage, `/w/{ws}/usage` (the served `GET …/usage`): what this month used, of its budget where there is one, who or
     what used it, and the budgets. Month and grouping live in the address. The server decides whose use counts. A line
     says what is missing from the hours, only when something is. The CSV file has every figure of the answer. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/usage.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { joined } from "#lib/settings/joined.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import type { IconName } from "#lib/ui/icons.ts";
  import ListRow from "#lib/ui/ListRow.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { budgetsQuery, budgetStatusQuery, percentOf, wholeBudget } from "#lib/usage/budget-queries.ts";
  import { forecastQuery } from "#lib/usage/advice.ts";
  import { csvName, csvOf } from "#lib/usage/csv.ts";
  import { saveCsv } from "#lib/csv.ts";
  import { usageKeys as keys } from "#lib/usage/keys.ts";
  import {
    GROUPS,
    groupWord,
    hourColumns,
    monthText,
    parseGroup,
    parseView,
    rangeOf,
    type Row,
    rowsOf,
    special,
    tagOf,
    tooOld,
    type UsageBody,
    type View,
    viewSearch,
  } from "#lib/usage/model.ts";
  import Spent from "#lib/usage/Spent.svelte";

  const PAGE = 50;
  const loadBudgets = () => import("#lib/usage/Budgets.svelte");
  const loadAdvice = () => import("#lib/usage/SizeAdvice.svelte");

  const ws = $derived(page.params.ws ?? "");
  const view = $derived(parseView(shownUrl().searchParams));
  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const hf = $derived(new Intl.NumberFormat(loc, { minimumFractionDigits: 1, maximumFractionDigits: 1 }));
  const list = $derived(new Intl.ListFormat(loc));
  // When a read finds the window closed (a refetch on focus a day later, say), it says so here, and the page turns
  // to the closed note: the server answers no team or tag view that starts more than 35 days back.
  let closedAt = $state(0);
  const old = $derived(tooOld(view, Math.max(closedAt, Date.now())));
  const usage = createQuery(() => {
    const of = view;
    const space = ws;
    return {
      queryKey: keys.usage(space, of),
      enabled: !old,
      queryFn: async () => {
        const at = Date.now();
        if (tooOld(of, at)) {
          closedAt = at;
          throw new Error("the window has closed");
        }
        return body(
          await api.GET("/api/v1/w/{ws}/usage", {
            params: { path: { ws: space }, query: { group_by: of.by, ...rangeOf(of.period, at) } },
          }),
        );
      },
    };
  });
  // The month against its budget. The page works without it, so a failure only leaves the month's own sum.
  const budgets = createQuery(() => ({ ...budgetsQuery(ws), enabled: view.period === "month" }));
  const budget = $derived(view.period === "month" ? wholeBudget(budgets.data) : undefined);
  const status = createQuery(() => ({ ...budgetStatusQuery(ws, budget?.id ?? ""), enabled: budget !== undefined }));
  const settled = $derived(view.period !== "month" || (!budgets.isPending && (!budget || !status.isPending)));

  // For admins only, as is the sight of everyone's use. The page works without it, so a failure says nothing.
  const everyones = $derived(usage.data?.scope === "workspace" && view.period === "month");
  const forecast = createQuery(() => ({ ...forecastQuery(ws), enabled: everyones }));
  const expected = $derived(everyones ? forecast.data : undefined);

  const noRate = $derived(expected?.reason === "no_rate" && expected.cost_missing_sizes.length > 0);
  /** One line for both costs, with the sizes of both answers: they are read apart, so one may know a size more. */
  const bothUnknown = $derived(noRate && usage.data?.totals.cost == null);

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

  const u = $derived(usage.data);
  const rows = $derived(rowsOf(u?.groups ?? [], view.by, loc));
  const has = $derived(u ? hourColumns(u) : { core: false, cost: false });
  const unmetered = $derived(new Set(u?.not_metered_computes.map((c) => c.id)));
  const month = $derived(monthText(rangeOf(view.period, Date.now()).from, loc));
  // Back to the first rows whenever the view changes.
  let more = $state({ of: "", pages: 1 });
  const viewKey = $derived(`${ws} ${view.period} ${view.by}`);
  const shown = $derived(rows.slice(0, PAGE * (more.of === viewKey ? more.pages : 1)));

  /** The month in one number: what its budget says, else the hours, else the queries. */
  const spent = $derived.by(() => {
    if (!settled) return undefined;
    const used = status.data?.spent;
    if (budget && used != null) {
      const percent = percentOf(used, budget.amount);
      return {
        n: nf.format(used),
        text: m.ofBudget({ amount: nf.format(budget.amount), month: monthText(`${status.data?.month}-01`, loc) }),
        percent,
        label: m.percentUsed({ n: percent }),
        over: used >= budget.amount,
      };
    }
    if (!u) return undefined;
    if (u.totals.core_hours != null) return { n: hf.format(u.totals.core_hours), text: m.hoursIn({ month }) };
    return { n: nf.format(u.totals.queries), text: m.queriesIn({ month }) };
  });

  function iconOf(r: Row): IconName {
    if (special(r)) return r.figures.kind === "idle" ? "pause" : "more";
    if (tagOf(view.by) !== undefined) return "folder";
    switch (view.by) {
      case "agent":
      case "compute":
        return "cpu";
      case "job":
        return "jobs";
      case "team":
        return "users";
      case "day":
        return "hist";
      default:
        return r.figures.person_kind === "service" ? "key" : r.figures.person_kind === "agent" ? "cpu" : "user";
    }
  }
  function endOf(r: Row): string | undefined {
    if (view.by === "compute" && unmetered.has(r.figures.compute ?? "")) return m.notMetered();
    const hours = r.figures.core_hours;
    if (hours == null) return has.core ? undefined : m.queryCount({ count: r.figures.queries });
    return hours > 0 && hours < 0.05 ? m.hoursTiny() : m.hoursShort({ n: hf.format(hours) });
  }
  const lineOf = (r: Row) =>
    joined([r.note, special(r) || !has.core ? "" : m.queryCount({ count: r.figures.queries })]);
  // A compute's page is found by its name, and the name of a deleted one can be another's now: only one that is listed
  // has a link. The page works without them, so a failure says nothing.
  const computes = createQuery(() => ({ ...computesQuery(ws), enabled: view.by === "compute" }));
  const computeNames = $derived(new Map(computes.data?.items.map((c) => [c.id, c.name])));
  function hrefOf(r: Row): string | undefined {
    if (!r.known || special(r)) return undefined;
    const { person, person_name, job, compute } = r.figures;
    if (view.by === "person" && person && person_name && mayOpenAccess)
      return resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: person });
    if (view.by === "job" && job) return resolve("/(app)/w/[ws]/jobs/[job]", { ws, job });
    const name = view.by === "compute" && compute ? computeNames.get(compute) : undefined;
    if (name) return resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: name });
    return undefined;
  }

  /** What the hours leave out, each only when it does. */
  function notesOf(of: UsageBody): string[] {
    const notes: string[] = [];
    if (of.basis !== "hours") notes.push(m.noHours());
    if (of.cores_missing_sizes.length > 0) notes.push(m.coresMissing({ sizes: list.format(of.cores_missing_sizes) }));
    // One size without a rate leaves no cost at all. An admin reads it above, with the expected cost.
    if (!bothUnknown && of.cost_missing_sizes.length > 0)
      notes.push(m.costMissing({ sizes: list.format(of.cost_missing_sizes) }));
    if (of.not_metered_computes.length > 0)
      notes.push(m.notMeteredLine({ names: list.format(of.not_metered_computes.map((c) => c.name)) }));
    if (of.reported_by_computes.length > 0) {
      const names = of.reported_by_computes.map((c) => m.reportedOne({ name: c.name, count: c.queries }));
      notes.push(m.reportedLine({ names: list.format(names) }));
    }
    if (view.by === "job" && of.basis === "hours") {
      const kinds = of.job_attribution.task_kinds;
      notes.push(kinds.length > 0 ? m.jobHours({ kinds: list.format(kinds) }) : m.jobNoHours());
    }
    if (of.truncated) notes.push(m.truncated({ shown: nf.format(of.groups.length) }));
    return notes;
  }

  function download() {
    if (!u) return;
    saveCsv(csvOf(rows, groupWord(view.by), u), csvName(ws, view.by, u));
  }

  function choose(change: Partial<View>) {
    const search = viewSearch({ ...view, ...change });
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved; the rule does not see through `+`
    void goto(resolve("/(app)/w/[ws]/usage", { ws }) + search, { replace: true, reset: false });
  }
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

{#snippet actions()}
  <button type="button" class="k-btn file" disabled={!u} onclick={download}>
    {m.download()}
  </button>
{/snippet}

<div class="k-page">
  <PageHead title={m.title()} help={m.help()} {actions} />

  {#if !old && usage.isLoadingError && !spent}
    <ErrorState read error={usage.error} onRetry={() => usage.refetch()} />
  {:else}
    {#if spent}<Spent {...spent} />
    {:else if !old}<Loading lines={1} />{/if}
    {#if u?.totals.cost != null}
      <p class="muted cost">
        {m.costLine({ n: nf.format(u.totals.cost) })}<HelpTip topic={m.cost()} help={m.costHelp()} />
      </p>
    {/if}
    {#if expected?.expected != null}
      <p class="muted cost">
        {m.expected({ amount: nf.format(expected.expected) })}<HelpTip
          topic={m.expectedTopic()}
          help={m.expectedHow({ count: expected.pace_days ?? 7 })}
        />
      </p>
    {:else if expected && noRate}
      <p class="muted cost">
        {#if bothUnknown}
          {@const sizes = new Set([...(u?.cost_missing_sizes ?? []), ...expected.cost_missing_sizes])}
          {m.costsMissing({ sizes: list.format(sizes) })}
        {:else}
          {m.expectedNoRate({ sizes: list.format(expected.cost_missing_sizes) })}
        {/if}
      </p>
    {/if}
    {#if u?.scope === "own"}<p class="muted">{m.ownOnly()}</p>{/if}

    <section class="k-part" aria-labelledby="used-by">
      <div class="k-part-head">
        <h2 id="used-by">{m.usedBy()}</h2>
        <span class="k-select-wrap by">
          <select
            class="k-select"
            aria-labelledby="used-by"
            value={view.by}
            onchange={(e) => choose({ by: parseGroup(e.currentTarget.value) })}
          >
            {#each groups as by (by)}<option value={by}>{groupWord(by)}</option>{/each}
          </select><Icon name="cd" small />
        </span>
      </div>
      {#if old}
        <Empty title={m.tooOldTitle()} body={m.tooOldBody()} icon="usage" />
      {:else if usage.isLoadingError}
        <ErrorState read error={usage.error} onRetry={() => usage.refetch()} />
      {:else if !u}
        <Loading lines={4} />
      {:else if rows.length === 0}
        <Empty title={m.emptyTitle({ month })} body={m.emptyBody()} icon="usage" />
      {:else}
        <ul class="k-list k-list--facts" aria-labelledby="used-by">
          {#each shown as r (r.key)}
            <ListRow icon={iconOf(r)} name={r.name} href={hrefOf(r)} line={lineOf(r)} end={endOf(r)} />
          {/each}
        </ul>
        {#if shown.length < rows.length}
          <button
            type="button"
            class="k-btn more"
            onclick={() => (more = { of: viewKey, pages: (more.of === viewKey ? more.pages : 1) + 1 })}
          >
            {m.moreRows()}
          </button>
        {/if}
        {#each notesOf(u) as note (note)}<p class="muted note">{note}</p>{/each}
      {/if}
      <button
        type="button"
        class="k-btn k-btn--ghost period"
        onclick={() => choose({ period: view.period === "month" ? "last" : "month" })}
      >
        <Icon name="hist" />{view.period === "month" ? m.lastMonth() : m.thisMonth()}
      </button>
    </section>
  {/if}

  <Lazy load={loadBudgets}>
    {#snippet children(Budgets)}<Budgets {ws} />{/snippet}
  </Lazy>
  {#if everyones}
    <Lazy load={loadAdvice}>
      {#snippet children(SizeAdvice)}<SizeAdvice {ws} />{/snippet}
    </Lazy>
  {/if}
</div>

<style>
  .cost {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    margin-top: var(--space-2);
  }
  .muted {
    font: var(--t-body-s);
  }
  .by {
    margin-block: -6px;
  }
  .more,
  .note,
  .period {
    margin-top: var(--space-2);
  }
  /* Its icon starts where the rows' icons start. */
  .period {
    margin-left: -13px;
  }
  /* A file is for a desk; a phone has no use for the button. */
  @media (max-width: 767px) {
    .file {
      display: none;
    }
  }
</style>
