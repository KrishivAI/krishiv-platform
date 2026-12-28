<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Query, `/w/{ws}/queries/{id}` ( section 2.7, wireframe query.html; GetQuery shape,d-ui
     section 5.1): the outcome and the numbers that matter, one sentence naming the hottest operator with the advisor's
     suggestion, then tabs Profile (the plan with each operator's share of CPU time: gold and a percentage), Plan and
     Text; the side says where it ran. A gone compute shows the stored record; a record without a profile says so; a
     failed query shows its error, with "Why can't I?" for an access denial. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/queries.ts";
  import * as dm from "#lib/i18n/gen/queries-detail.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { stateView, type QueryState } from "#lib/queries/model.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import { sourceText } from "#lib/queries/words.ts";
  import { heat, hottest, profileRows, shareText, titleOf } from "#lib/queries/profile.ts";
  import { detailOf, ranOn, readRecord, type QueryRecord } from "#lib/queries/record.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { keys } from "#lib/query.ts";
  import { ownPath } from "#lib/nav.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import { errorHint } from "#lib/sql/hint.ts";
  import { planLines } from "#lib/sql/model.ts";
  import Empty from "#lib/states/Empty.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.id ?? "");
  // The server reads a query by the engine's id alone: the running or queued one, else the newest that ended.
  const live = (s: string | undefined) => s === "queued" || s === "running";

  const record = createQuery(() => ({
    queryKey: keys.query(ws, id),
    queryFn: () => readRecord(ws, id),
    // A query still queued or running is read again until it finishes (no `query.state` event in phase 1).
    refetchInterval: (q: { state: { data?: QueryRecord } }) => (live(q.state.data?.state) ? LIVE_POLL_MS : false),
    retry: false,
  }));
  // The compute by its name while it exists (a live record carries only its id); once the computes are read, a
  // finished record whose compute is not among them shows the stored record as a gone compute's. A queued or running
  // query's compute is not gone.
  const computes = createQuery(() => computesQuery(ws));
  const ran = $derived(computes.data ? ranOn(computes.data.items, record.data) : undefined);
  const q = $derived(
    record.data
      ? detailOf(record.data, ran?.name, !computes.data || ran !== undefined || live(record.data.state))
      : undefined,
  );
  // The person's name leads to their page in Access when the viewer may open it.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const people = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  const offer = $derived(record.data ? undefined : offerOf(record.error));
  const notFound = $derived(record.error instanceof ApiError && record.error.status === 404);

  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const cf = $derived(new Intl.NumberFormat(loc, { maximumSignificantDigits: 2 }));
  const dash = m.noValue();
  const dur = (ms: number | null | undefined) => (ms == null ? dash : durationText(ms, loc));
  const bytes = (n: number | null | undefined) => (n == null ? dash : dataBytes(n, loc));
  const num = (n: number | null | undefined) => (n == null ? dash : nf.format(n));

  const rows = $derived(q?.profile ? profileRows(q.plan, q.profile) : []);
  const hot = $derived(q?.profile ? hottest(q.profile) : undefined);
  const plan = $derived(q?.plan ? planLines(q.plan) : []);
  // The source link is the server's console path; only a path of this origin becomes a link.
  const sourceHref = $derived(q?.source_link ? ownPath(q.source_link, page.url.origin) : undefined);

  const TABS = ["profile", "plan", "text"] as const;
  type Tab = (typeof TABS)[number];
  let tab = $state<Tab>("profile");
  const tabEls: Partial<Record<Tab, HTMLButtonElement>> = {};
  const tabName = (t: Tab) => (t === "profile" ? dm.tabProfile() : t === "plan" ? dm.tabPlan() : dm.tabText());

  function onTabKey(e: KeyboardEvent) {
    const i = TABS.indexOf(tab);
    const next =
      e.key === "ArrowRight"
        ? TABS[(i + 1) % TABS.length]
        : e.key === "ArrowLeft"
          ? TABS[(i + TABS.length - 1) % TABS.length]
          : e.key === "Home"
            ? TABS[0]
            : e.key === "End"
              ? TABS[TABS.length - 1]
              : undefined;
    if (!next) return;
    e.preventDefault();
    tab = next;
    tabEls[next]?.focus();
  }
</script>

<svelte:head>
  <title>{q ? titleOf(q) : dm.detailTitle({ id })} · {ws} · {frame.productName()}</title>
</svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/queries", { ws })}>{dm.detailCrumb()}</a>
    <span aria-hidden="true">/</span>
    <span>{id}</span>
  </nav>

  {#if record.isPending}
    <Loading lines={6} />
  {:else if offer}
    <Refused {ws} {offer} />
  {:else if notFound}
    <Empty title={dm.notFoundTitle()} body={dm.notFoundBody()} icon="search" heading={1}>
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/queries", { ws })}>{dm.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if record.isError}
    <h1 class="sr-only">{m.title()}</h1>
    <ErrorState read error={record.error} onRetry={() => record.refetch()} />
  {:else if q}
    {@const view = stateView(q.state as QueryState)}
    <div class="k-page-head">
      <div>
        <h1>{titleOf(q)}</h1>
        <p class="sub qy-head-line">
          <span class={badgeClass(view.tone)}>{view.word}</span>
          {#if q.person && q.person_id && people}
            <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: q.person_id })}>{q.person}</a>
          {:else if q.person}<span>{q.person}</span>{/if}
          {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
          {#if q.source}
            {#if sourceHref}
              <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- a checked path of this origin (ownPath) -->
              <a href={sourceHref}>{sourceText(q.source, q.source_name)}</a>
            {:else}
              <span>{sourceText(q.source, q.source_name)}</span>
            {/if}
          {/if}
          {#if q.query_tag}<span class="qy-tag">{m.taggedAs({ tag: q.query_tag })}</span>{/if}
          {#if q.started_at ?? q.submitted_at}
            <span>{startedText(q.started_at ?? q.submitted_at ?? "", Date.now(), loc)}</span>
          {/if}
        </p>
      </div>
    </div>

    {#if q.compute_present === false && q.compute}
      <p class="k-note qy-note" role="note">{dm.computeGone({ compute: q.compute })}</p>
    {/if}

    {#if q.error}
      {@const hint = errorHint(q.error.error_class)}
      <section class="qy-error-panel" aria-labelledby="qy-error-title">
        <h2 id="qy-error-title">{dm.errorTitle()}</h2>
        {#if q.error.message}<p>{q.error.message}</p>{/if}
        {#if hint}<p>{hint}</p>{/if}
        <dl class="qy-dl">
          <dt>{dm.errorClass()}</dt>
          <dd><code>{q.error.error_class}</code></dd>
          {#if q.error.sqlstate}
            <dt>{dm.errorState()}</dt>
            <dd><code>{q.error.sqlstate}</code></dd>
          {/if}
          {#if q.error.position}
            <dt>{dm.errorWhere()}</dt>
            <dd>
              {q.error.position.column == null
                ? dm.errorLine({ line: q.error.position.line })
                : dm.errorLineColumn({ line: q.error.position.line, column: q.error.position.column })}
            </dd>
          {/if}
          {#if q.error.support_id}
            <dt>{dm.errorSupport()}</dt>
            <dd><code>{q.error.support_id}</code></dd>
          {/if}
        </dl>
        {#if q.error.access_denied}
          <details class="qy-why">
            <summary>{dm.whyCant()}</summary>
            <p>{dm.whyCantBody()}</p>
          </details>
        {/if}
      </section>
    {/if}

    <div class="qy-body">
      <div class="qy-main">
        <dl class="qy-stats" aria-label={dm.statsLabel()}>
          <div>
            <dt>{dm.statWall()}</dt>
            <dd>{dur(q.wall_ms)}</dd>
          </div>
          <div>
            <dt>{dm.statCpu()}</dt>
            <dd>{dur(q.cpu_ms)}</dd>
          </div>
          <div>
            <dt>{dm.statRead()}</dt>
            <dd>{bytes(q.bytes_read)}</dd>
          </div>
          <div>
            <dt>{dm.statRows()}</dt>
            <dd>{num(q.rows)}</dd>
          </div>
          <div>
            <dt>{dm.statMemory()}</dt>
            <dd>{bytes(q.peak_memory_bytes)}</dd>
          </div>
          <div>
            <dt>{dm.statSpill()}</dt>
            <dd>{bytes(q.spill_bytes)}</dd>
          </div>
          <div>
            <dt>{dm.statCost()}</dt>
            <dd>{q.cost_credits == null ? dash : dm.credits({ amount: cf.format(q.cost_credits) })}</dd>
          </div>
        </dl>

        {#if hot}
          <div class="qy-hot">
            <p class="qy-hot-line">{dm.hotLine({ share: shareText(hot.share, loc), operator: hot.name })}</p>
            {#if q.advice}<p>{q.advice}</p>{/if}
          </div>
        {/if}

        <div class="k-tabs" role="tablist" aria-label={dm.tabsLabel()} tabindex="-1" onkeydown={onTabKey}>
          {#each TABS as t (t)}
            <button
              bind:this={tabEls[t]}
              id="qy-tab-{t}"
              role="tab"
              class="k-tab"
              aria-selected={tab === t}
              aria-controls="qy-panel-{t}"
              tabindex={tab === t ? 0 : -1}
              onclick={() => (tab = t)}
            >
              {tabName(t)}
            </button>
          {/each}
        </div>

        <div id="qy-panel-{tab}" role="tabpanel" aria-labelledby="qy-tab-{tab}" class="qy-panel">
          {#if tab === "profile"}
            {#if q.profile == null}
              <p class="qy-quiet">{live(q.state) ? dm.profilePending() : dm.profileNone()}</p>
            {:else if q.profile.length === 0}
              <p class="qy-quiet">{dm.profileEmpty()}</p>
            {:else}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <div class="k-grid-wrap" tabindex="0" role="region" aria-label={dm.tabProfile()}>
                <table class="k-grid qy-profile">
                  <thead>
                    <tr>
                      <th>{dm.colOperator()}</th>
                      <th>{dm.colShare()}</th>
                      <th class="num">{dm.colCpu()}</th>
                      <th class="num c-opt2">{dm.colRowsOut()}</th>
                      <th class="num c-opt2">{dm.colMemory()}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {#each rows as r (r.id)}
                      <tr data-heat={heat(r.share)}>
                        <td class="qy-op qy-depth-{Math.min(r.depth, 8)}">{r.name}</td>
                        <td class="qy-share">
                          {#if r.share != null}
                            <progress
                              class="k-heat h{heat(r.share)}"
                              max="1000"
                              value={Math.round(r.share * 1000)}
                              aria-hidden="true"
                            ></progress>
                            <span class="qy-share-text">{shareText(r.share, loc)}</span>
                          {:else}
                            {dash}
                          {/if}
                        </td>
                        <td class="num">{dur(r.time_ms)}</td>
                        <td class="num c-opt2">{num(r.rows)}</td>
                        <td class="num c-opt2">{bytes(r.peak_memory_bytes)}</td>
                      </tr>
                    {/each}
                  </tbody>
                </table>
                <div class="k-grid-foot"><span>{dm.profileFoot()}</span></div>
              </div>
            {/if}
          {:else if tab === "plan"}
            {#if q.plan_pending}
              <p class="qy-quiet">{dm.planPending()}</p>
            {:else if plan.length === 0}
              <p class="qy-quiet">{dm.planNone()}</p>
            {:else}
              <ul class="qy-plan">
                {#each plan as l, i (i)}
                  <li class="qy-depth-{Math.min(l.depth, 8)}">{l.name}</li>
                {/each}
              </ul>
            {/if}
          {:else}
            {#if q.text_hidden}
              <p class="qy-quiet">{dm.textHidden()}</p>
            {:else}
              <pre class="qy-sql">{q.text ?? ""}</pre>
            {/if}
          {/if}
        </div>
      </div>

      <aside class="qy-side" aria-labelledby="qy-where-title">
        <h2 id="qy-where-title">{dm.whereTitle()}</h2>
        <dl class="qy-dl">
          {#if q.compute}
            <dt>{dm.whereCompute()}</dt>
            <dd>
              {#if q.compute_present === false}
                {q.compute}
              {:else}
                <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: q.compute })}>{q.compute}</a>
              {/if}
            </dd>
          {/if}
          {#if q.engine_version}<dt>{dm.whereEngine()}</dt>
            <dd>{q.engine_version}</dd>{/if}
          {#if q.session}<dt>{dm.whereSession()}</dt>
            <dd><code>{q.session}</code></dd>{/if}
          <dt>{dm.whereQuery()}</dt>
          <dd><code>{q.id}</code></dd>
        </dl>
      </aside>
    </div>
  {/if}
</div>
