<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Query, `/w/{ws}/queries/{id}`: the outcome beside the title, the error of a failed query, the SQL, then what it took
     in one row and the rest under Details. The box at the side links the compute and the job run it belongs to. The
     profile and the plan are shown only when the record holds them. "Open in the SQL editor" opens the text and never
     runs it: the record's values are masked. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { ownVisit, readOne } from "#lib/activity/one-query.ts";
  import { forget } from "#lib/forget.ts";
  import { isNotServed } from "#lib/frame/absence.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/queries.ts";
  import * as dm from "#lib/i18n/gen/queries-detail.ts";
  import * as lm from "#lib/i18n/gen/queries-list.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { stateView, type QueryState } from "#lib/queries/model.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import { sourceText } from "#lib/queries/words.ts";
  import { heat, hottest, profileRows, shareText, titleOf } from "#lib/queries/profile.ts";
  import { openMasked } from "#lib/queries/again.ts";
  import { detailOf, ranOn, readRecord, type QueryRecord } from "#lib/queries/record.ts";
  import { computesQuery } from "#lib/computes/queries.ts";
  import { keys } from "#lib/query.ts";
  import { ownPath } from "#lib/nav.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import CopyLink from "#lib/share/CopyLink.svelte";
  import { errorHint } from "#lib/sql/hint.ts";
  import { planLines } from "#lib/sql/plan.ts";
  import { encodePath } from "#lib/sql/saved.ts";
  import Empty from "#lib/states/Empty.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const client = useQueryClient();
  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.id ?? "");
  // The engine's id is unique within a session only. A link that knows the compute and the session says them; without
  // them the server takes the running or queued one, else the newest that ended.
  const compute = $derived(page.url.searchParams.get("compute") ?? "");
  const session = $derived(page.url.searchParams.get("session") ?? "");
  const live = (s: string | undefined) => s === "queued" || s === "running";

  const one = $derived.by(() => {
    const [w, of, at] = [ws, id, { compute, session }];
    // Without them another query can get the id later: from the first read on, this one is read by its own key, and
    // nothing of it is kept for the next visit, which asks for the id anew.
    const exact = compute !== "" && session !== "";
    const queryKey = exact ? keys.query(w, of, at) : ([...keys.query(w, of, at), ...ownVisit()] as const);
    let ownKey: string | undefined;
    const queryFn = async () => {
      const read = ownKey ? await readOne(w, ownKey) : await readRecord(w, of, at);
      ownKey = read.id;
      return read;
    };
    return { queryKey, queryFn, ...(!exact && { gcTime: 0 }) };
  });
  const record = createQuery(() => ({
    ...one,
    // A query still queued or running is read again until it finishes (no `query.state` event in phase 1).
    refetchInterval: (q: { state: { data?: QueryRecord } }) => (live(q.state.data?.state) ? LIVE_POLL_MS : false),
    retry: false,
  }));
  // It may be read no longer: then its text, read before, is not shown either, also when a later read fails otherwise.
  const notFound = $derived(record.error instanceof ApiError && record.error.status === 404);
  $effect(() => {
    if (notFound) forget(client, one.queryKey);
  });
  const shown = $derived(notFound ? undefined : record.data);
  // The compute by its name while it exists (a live record carries only its id); once the computes are read, a
  // finished record whose compute is not among them shows the stored record as a gone compute's. A queued or running
  // query's compute is not gone.
  const computes = createQuery(() => computesQuery(ws));
  const ran = $derived(computes.data ? ranOn(computes.data.items, shown) : undefined);
  const q = $derived(
    shown ? detailOf(shown, ran?.name, !computes.data || ran !== undefined || live(shown.state)) : undefined,
  );
  // The person's name leads to their page in Access when the viewer may open it.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const people = $derived(isNotServed(caps.error) || (caps.data?.menu.includes("access") ?? false));
  const offer = $derived(shown ? undefined : offerOf(record.error));

  const loc = $derived(locale());
  const nf = $derived(new Intl.NumberFormat(loc));
  const dash = m.noValue();
  const dur = (ms: number | null | undefined) => (ms == null ? dash : durationText(ms, loc));
  const bytes = (n: number | null | undefined) => (n == null ? dash : dataBytes(n, loc));
  const num = (n: number | null | undefined) => (n == null ? dash : nf.format(n));

  const rows = $derived(q?.profile ? profileRows(q.plan, q.profile) : []);
  const hot = $derived(q?.profile ? hottest(q.profile) : undefined);
  const plan = $derived(q?.plan ? planLines(q.plan) : []);
  // The source link is the server's console path; only a path of this origin becomes a link.
  const sourceHref = $derived(q?.source_link ? ownPath(q.source_link, page.url.origin) : undefined);

  // A queued or running query has no numbers yet: a fact without a value is left out.
  const facts = $derived(
    q
      ? [
          ...(q.wall_ms == null ? [] : [{ label: lm.colDuration(), value: dur(q.wall_ms) }]),
          ...(q.bytes_read == null ? [] : [{ label: dm.statRead(), value: bytes(q.bytes_read), help: dm.helpRead() }]),
          ...(q.rows == null ? [] : [{ label: dm.statRows(), value: num(q.rows), help: dm.helpRows() }]),
          ...(q.started_at ? [{ label: lm.colStarted(), value: startedText(q.started_at, Date.now(), loc) }] : []),
          ...(q.person ? [{ label: m.filterPerson(), value: q.person_id && people ? person : q.person }] : []),
        ]
      : [],
  );
  const details = $derived(
    q
      ? [
          { label: dm.statWaited(), value: q.queued_ms },
          { label: dm.statCpu(), value: q.cpu_ms },
        ].flatMap((d) => (d.value == null ? [] : [{ label: d.label, value: dur(d.value) }]))
      : [],
  );
  const memory = $derived(
    q
      ? [
          { label: dm.statMemory(), value: q.peak_memory_bytes },
          { label: dm.statSpill(), value: q.spill_bytes },
        ].flatMap((d) => (d.value == null ? [] : [{ label: d.label, value: bytes(d.value) }]))
      : [],
  );

  const reason = (e: unknown) => (e instanceof Error ? e.message : String(e));
  const again = createMutation(() => ({
    // Read anew: the person may have lost the right to read it since the page was opened, and its text with it.
    mutationFn: async ({ read, w }: { read: typeof one; w: string }) =>
      openMasked(w, (await client.fetchQuery({ ...read, staleTime: 0 })).statement_text),
    onSuccess: (path: string) => goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: encodePath(path) })),
  }));
</script>

<svelte:head>
  <title>{q ? titleOf(q) : dm.detailTitle({ id })} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>

{#snippet state()}
  {#if q}
    {@const view = stateView(q.state as QueryState)}
    <span class={badgeClass(view.tone)}>{view.word}</span>
    {#if q.reported}<span class="k-badge k-badge--nodot">{m.reportedMark()}</span>{/if}
    {#if q.query_tag}<span class="qy-tag">{m.taggedAs({ tag: q.query_tag })}</span>{/if}
  {/if}
{/snippet}
{#snippet person()}
  {#if q?.person_id}
    <a href={resolve("/(app)/w/[ws]/access/[principal]", { ws, principal: q.person_id })}>{q.person}</a>
  {/if}
{/snippet}
{#snippet actions()}
  <CopyLink />
  {#if q?.text}
    <button
      type="button"
      class="k-btn k-btn--primary"
      disabled={again.isPending}
      onclick={() => again.mutate({ read: one, w: ws })}
    >
      {dm.openInEditor()}
    </button>
  {/if}
{/snippet}

<div class="k-page">
  {#if notFound && !offer}
    <Empty title={dm.notFoundTitle()} body={dm.notFoundBody()} icon="search" heading={1}>
      {#snippet actions()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/queries", { ws })}>{dm.backToList()}</a>
      {/snippet}
    </Empty>
  {:else if offer}
    <Refused {ws} {offer} />
  {:else}
    <PageHead
      title={q ? titleOf(q) : dm.detailTitle({ id })}
      back={{ href: resolve("/(app)/w/[ws]/queries", { ws }), label: dm.detailCrumb() }}
      badge={q ? state : undefined}
      actions={q ? actions : undefined}
    />
    {#if record.isPending}
      <Loading lines={6} />
    {:else if !q}
      <ErrorState read error={record.error} onRetry={() => record.refetch()} />
    {:else}
      <p class="qy-quiet qy-reader">{dm.shareReader()}</p>
      {#if again.isError}
        <ErrorState title={lm.runAgainFailed({ reason: reason(again.error) })} error={again.error} />
      {/if}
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

      {#if q.text_hidden}
        <p class="qy-quiet">{dm.textHidden()}</p>
      {:else if q.text}
        <!-- A long query scrolls in its box, so what it took stays in sight. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="k-panel qy-sql" tabindex="0" role="region" aria-label={dm.sqlLabel()}>{q.text}</pre>
      {/if}
      {#if facts.length > 0}<Facts items={facts} />{/if}

      <div class="qy-body">
        <div class="qy-main">
          {#if hot && rows.length > 0}
            <section aria-labelledby="qy-profile-title">
              <h2 id="qy-profile-title">{dm.tabProfile()}</h2>
              <div class="qy-hot">
                <p class="qy-hot-line">{dm.hotLine({ share: shareText(hot.share, loc), operator: hot.name })}</p>
                {#if q.advice}<p>{q.advice}</p>{/if}
              </div>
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
            </section>
          {/if}
          {#if plan.length > 0}
            <section aria-labelledby="qy-plan-title">
              <h2 id="qy-plan-title">{dm.tabPlan()}</h2>
              <ul class="qy-plan">
                {#each plan as l, i (i)}
                  <li class="qy-depth-{Math.min(l.depth, 8)}">{l.name}</li>
                {/each}
              </ul>
            </section>
          {/if}
          <section aria-labelledby="qy-details-title">
            <h2 id="qy-details-title">{dm.detailsTitle()}</h2>
            <dl class="qy-dl">
              {#each [...details, ...memory] as d (d.label)}
                <dt>{d.label}</dt>
                <dd>{d.value}</dd>
              {/each}
              <dt>{lm.colSource()}</dt>
              <dd>
                {#if sourceHref}
                  <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- a checked path of this origin (ownPath) -->
                  <a href={sourceHref}>{sourceText(q.source, q.source_name)}</a>
                {:else}
                  {sourceText(q.source, q.source_name)}
                {/if}
              </dd>
              {#if q.engine_version}
                <dt>{dm.whereEngine()}</dt>
                <dd>{q.engine_version}</dd>
              {/if}
              {#if q.session}
                <dt>{dm.whereSession()}</dt>
                <dd><code>{q.session}</code></dd>
              {/if}
              <dt>{dm.whereQuery()}</dt>
              <dd><code>{q.id}</code></dd>
            </dl>
          </section>
        </div>

        <aside class="k-panel qy-side" aria-labelledby="qy-connected-title">
          <div class="k-panel-head"><h2 id="qy-connected-title">{dm.connected()}</h2></div>
          <ul class="k-rows">
            <li>
              <Icon name="cpu" small />
              {#if q.compute_present === false}
                <span>{q.compute}</span>
              {:else}
                <a href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: q.compute })}>{q.compute}</a>
              {/if}
              <span class="meta">{dm.whereCompute()}</span>
            </li>
            {#if q.job_id && q.job_run_id}
              <li>
                <Icon name="jobs" small />
                <a href={resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: q.job_id, run: q.job_run_id })}>
                  {m.sourceJobRun()}
                </a>
              </li>
            {/if}
          </ul>
        </aside>
      </div>
    {/if}
  {/if}
</div>
