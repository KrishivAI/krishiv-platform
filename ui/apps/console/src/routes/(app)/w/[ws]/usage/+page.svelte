<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Usage, `/w/{ws}/usage` (the served `GET …/usage`): the totals of a period and one table grouped by person,
     agent, job, compute or day; both choices live in the address. The server decides whose queries count and its
     `scope` says which. Compute hours show once the server measures them (null until then). -->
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
  import { usageKeys as keys } from "#lib/usage/keys.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import {
    GROUPS,
    groupWord,
    parseView,
    PERIODS,
    periodWord,
    rangeOf,
    rangeText,
    rowsOf,
    timeText,
    viewSearch,
    type View,
  } from "#lib/usage/model.ts";

  const PAGE = 50;

  const ws = $derived(page.params.ws ?? "");
  const view = $derived(parseView(page.url.searchParams));
  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const usage = createQuery(() => ({
    queryKey: keys.usage(ws, view),
    queryFn: async () =>
      body(
        await api.GET("/api/v1/w/{ws}/usage", {
          params: { path: { ws }, query: { group_by: view.by, ...rangeOf(view.period, Date.now()) } },
        }),
      ),
  }));
  const rows = $derived(rowsOf(usage.data?.groups ?? [], view.by, loc));
  // Back to the first rows whenever the view changes.
  let more = $state({ of: "", pages: 1 });
  const viewKey = $derived(`${ws} ${view.period} ${view.by}`);
  const shown = $derived(rows.slice(0, PAGE * (more.of === viewKey ? more.pages : 1)));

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
  </div>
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
      <select
        class="k-select"
        value={view.by}
        onchange={(e) => choose({ by: GROUPS.find((g) => g === e.currentTarget.value) ?? "person" })}
      >
        {#each GROUPS as g (g)}<option value={g}>{groupWord(g)}</option>{/each}
      </select>
    </label>
  </div>

  {#if usage.isPending}
    <Loading lines={5} />
  {:else if usage.isError}
    <ErrorState read error={usage.error} onRetry={() => usage.refetch()} />
  {:else}
    {@const u = usage.data}
    <p class="us-line">
      {rangeText(u.from, u.to, loc)}. {u.scope === "workspace" ? m.scopeWorkspace() : m.scopeOwn()}
    </p>
    {#if u.totals.queries === 0}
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
        {#if u.compute_hours != null}
          <div>
            <dt>{m.computeHours()}</dt>
            <dd>{nf.format(u.compute_hours)}</dd>
          </div>
        {/if}
      </dl>
      {#if u.compute_hours == null}<p class="us-line">{m.noHours()}</p>{/if}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.tableLabel({ group: groupWord(view.by) })}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th>{groupWord(view.by)}</th>
              <th class="num">{m.queries()}</th>
              <th class="num">{m.time()}</th>
              <th class="num">{m.cpuTime()}</th>
              <th class="num">{m.dataRead()}</th>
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
