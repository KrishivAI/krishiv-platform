<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Home's content: what needs the person, what to continue, two charts of the dashboard changed last, what runs next and
     what runs now. A part without rows is not there, and the parts that are fill every row of the page. Before there is
     a table it says how to get one; to a person who sees no data and may bring none, whom to ask. Home loads this on
     demand: the frame around it stays within its script budget. The start stays when the rest cannot be read. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import type { Attachment } from "svelte/attachments";
  import { alertsQuery } from "#lib/alerts/queries.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { TABLE_LOADS_SERVED } from "#lib/catalog/served.ts";
  import { COMPUTE_STOPPED } from "#lib/computes/model.ts";
  import { usableComputesQuery } from "#lib/computes/queries.ts";
  import { readChoices, runBody } from "#lib/dashboards/choices.ts";
  import "#lib/dashboards/dashboards.css";
  import { computeKey, type Panel } from "#lib/dashboards/document.ts";
  import { dashboardQuery, dashboardsKey, runQuery } from "#lib/dashboards/queries.ts";
  import { dashboardRuns, rememberDashboardRuns } from "#lib/prefs.ts";
  import {
    agoStart,
    agoText,
    attentionRows,
    continueRows,
    failedRunsQuery,
    forText,
    holdsQuery,
    homeBoardsQuery,
    homeQuery,
    homeRunsQuery,
    nextFires,
    ownQueriesQuery,
    partWidths,
    recentId,
    requestRows,
    ROWS_SHOWN,
    runningRows,
    soonText,
    type Target,
  } from "#lib/home.ts";
  import * as m from "#lib/i18n/gen/home.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { jobFiresQuery } from "#lib/jobs/queries.ts";
  import { consolePath } from "#lib/nav.ts";
  import { DEFAULT_FILTERS } from "#lib/queries/model.ts";
  import { liveQuery } from "#lib/queries/queries.ts";
  import { waiting } from "#lib/requests/list.ts";
  import { requestsQuery } from "#lib/requests/queries.ts";
  import { ACCESS_REQUESTS_SERVED } from "#lib/requests/served.ts";
  import { sampleRefused } from "#lib/sample.ts";
  import { capabilitiesQuery, meQuery } from "#lib/session.ts";
  import { askedLevel } from "#lib/share/levels.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";

  const { ws }: { ws: string } = $props();
  const client = useQueryClient();

  const caps = createQuery(() => capabilitiesQuery(ws));
  const me = createQuery(() => meQuery());
  const opens = (entry: string) => caps.data?.menu.includes(entry) ?? false;
  const mayCreate = (kind: string) => caps.data?.create.includes(kind) ?? false;

  const home = createQuery(() => homeQuery(ws));
  const alerts = createInfiniteQuery(() => ({
    ...alertsQuery(ws, true),
    enabled: opens("alerts"),
    refetchInterval: 60_000,
  }));
  // The list has no filter for a firing alert, so every page of the person's own is read.
  $effect(() => {
    if (alerts.hasNextPage && !alerts.isFetching && !alerts.isError) void alerts.fetchNextPage();
  });
  const live = createQuery(() =>
    liveQuery(
      ws,
      DEFAULT_FILTERS,
      { me: me.data?.id, compute: undefined },
      opens("queries") && me.data?.id !== undefined,
    ),
  );
  const running = createQuery(() => homeRunsQuery(ws, opens("jobs")));
  const failed = createQuery(() => failedRunsQuery(ws, opens("jobs")));
  const requests = createInfiniteQuery(() => ({ ...requestsQuery(ws), enabled: ACCESS_REQUESTS_SERVED }));
  // As the alerts: one this person decides may be on a later page.
  $effect(() => {
    if (requests.hasNextPage && !requests.isFetching && !requests.isError) void requests.fetchNextPage();
  });
  const fires = createQuery(() => ({ ...jobFiresQuery(ws), enabled: opens("jobs") }));
  const holds = createQuery(() => ({ ...holdsQuery(ws), enabled: opens("catalog") }));

  // The names only: a list that cannot be read leaves the rows without them.
  const hasQuery = $derived(home.data?.recent.some((r) => r.kind === "query") ?? false);
  const queries = createQuery(() => ownQueriesQuery(ws, me.data?.id, hasQuery || opens("queries")));

  // Two charts of the dashboard changed last. They run on its compute, so only while that runs: opening Home starts none.
  const boards = createQuery(() => homeBoardsQuery(ws, opens("dashboards")));
  const board = $derived(boards.data?.find((b) => b.charts.length > 0));
  const compute = $derived(board?.board.compute ?? home.data?.compute?.name);
  /** As the server does: a dashboard on `ETL` runs on the compute `etl`. */
  const sameCompute = (a: string | undefined, b: string | undefined) =>
    a !== undefined && b !== undefined && computeKey(a) === computeKey(b);
  const elsewhere = $derived(compute !== undefined && !sameCompute(compute, home.data?.compute?.name));
  const computes = createQuery(() => ({ ...usableComputesQuery(ws), enabled: elsewhere && home.data !== undefined }));
  /** What a panel's run says when the compute did not run any more. */
  const ASLEEP = ["KRISHIV_STATEMENT_NOT_RUN", COMPUTE_STOPPED];
  /** The compute was about to stop when the charts were to run: they stay away for this visit. */
  let stopping = $state(false);
  const awake = $derived(
    !stopping &&
      (elsewhere
        ? computes.data?.items.find((c) => sameCompute(c.name, compute))?.state
        : home.data?.compute?.state) === "running",
  );
  /**
   * What is known here may be minutes old, and a run starts a compute that sleeps: both are read again right before
   * it, and one that is to stop within a minute is left to stop. The run itself asks for a compute that runs, so one that
   * stops in between is not started either. The run names the version, so that a dashboard which changed in between,
   * and may have another compute, starts nothing. A read that differs lands in the cache, which takes the charts away or
   * runs those of the newer version.
   */
  async function stillRuns(of: NonNullable<typeof board>): Promise<void> {
    const [stored, mine, { items }] = await Promise.all([
      client.fetchQuery({ ...dashboardQuery(ws, of.id), staleTime: 0 }),
      client.fetchQuery({ ...homeQuery(ws), staleTime: 0 }),
      client.fetchQuery({ ...usableComputesQuery(ws), staleTime: 0 }),
    ]);
    if (stored.version !== of.version) {
      void client.invalidateQueries({ queryKey: [...dashboardsKey(ws), "home"] });
      throw new Error("the dashboard has a newer version");
    }
    const on = of.board.compute ?? mine.compute?.name;
    const listed = items.find((c) => sameCompute(c.name, on));
    const state = sameCompute(on, mine.compute?.name) ? mine.compute?.state : listed?.state;
    stopping = Boolean(listed?.idle_stop_at) && Date.parse(listed?.idle_stop_at ?? "") - Date.now() < 60_000;
    if (state !== "running" || stopping) throw new Error("the compute does not run, or not for long");
  }
  const charts = createQuery(() => {
    const of = board;
    const run = runQuery(ws, of?.id ?? "", {
      version: of?.version,
      refresh: "off",
      enabled: of !== undefined && awake,
      request: of
        ? {
            ...runBody(readChoices(new URLSearchParams(), of.board)),
            panels: of.charts.map((p) => p.id),
            version: of.version,
            only_running: true,
          }
        : {},
    });
    return {
      ...run,
      queryFn: async () => {
        if (of) await stillRuns(of);
        try {
          const ran = await run.queryFn();
          if (ran.panels.some((p) => ASLEEP.includes(p.error_class ?? ""))) {
            void client.invalidateQueries({ queryKey: homeQuery(ws).queryKey });
            void client.invalidateQueries({ queryKey: usableComputesQuery(ws).queryKey });
            stopping = true;
            throw new Error("the compute stopped before the charts ran");
          }
          return ran;
        } catch (error) {
          if (error instanceof ApiError && error.status === 412)
            void client.invalidateQueries({ queryKey: [...dashboardsKey(ws), "home"] });
          throw error;
        }
      },
      staleTime: 10 * 60_000,
    };
  });
  const chartRuns = $derived(new Map(charts.data?.panels.map((p) => [p.panel, p])));

  const asked = $derived(requests.data?.pages.flatMap((p) => p.items) ?? []);
  const toDecide = $derived(me.data ? requestRows(waiting(asked, me.data.id)) : []);
  const own = $derived(asked.filter((r) => r.state === "open" && r.requester.id === me.data?.id));
  const attention = $derived([
    ...attentionRows(
      alerts.data?.pages.flatMap((p) => p.items) ?? [],
      (failed.data ?? []).slice(0, ROWS_SHOWN),
      locale(),
    ),
    ...toDecide.slice(0, ROWS_SHOWN),
  ]);
  /** What dashboards ran: in this browser, and here where nothing can be stored. Read again with each run and history. */
  const ran = $derived.by(() => {
    void queries.dataUpdatedAt;
    return new Set([
      ...(charts.data?.panels.flatMap((p) => (p.statement_id ? [p.statement_id] : [])) ?? []),
      ...dashboardRuns(),
    ]);
  });
  // The history forgets a statement's id when its rows go, and keeps the query's own.
  $effect(() => {
    rememberDashboardRuns((queries.data ?? []).filter((q) => ran.has(q.statement_id ?? "")).map((q) => q.id));
  });
  // What ran and does not any more has ended: it is work to continue now, or a failure that needs the person.
  let ranLast: readonly string[] = [];
  $effect(() => {
    const runs = [...(live.data ?? []), ...(running.data ?? [])].map((one) => one.id);
    const ended = ranLast.some((id) => !runs.includes(id));
    ranLast = runs;
    if (!ended) return;
    const lists = [["w", ws, "query", "home"], failedRunsQuery(ws, true).queryKey];
    void client.invalidateQueries({ queryKey: homeQuery(ws).queryKey, exact: true });
    for (const queryKey of lists) void client.invalidateQueries({ queryKey });
  });
  const now = $derived(runningRows(live.data ?? [], running.data ?? [], ran).slice(0, ROWS_SHOWN));
  const recent = $derived(
    continueRows(
      // What still runs has a part of its own.
      (home.data?.recent ?? []).filter(
        (r) => !live.data?.some((q) => recentId(q) === r.id) && !running.data?.some((run) => run.id === r.id),
      ),
      queries.data ?? [],
      ran,
    ),
  );
  let clock = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (clock = Date.now()), 10_000);
    return () => clearInterval(timer);
  });
  const next = $derived(nextFires(fires.data?.fires ?? [], clock));

  // One message for the page: a part that could not be read must not look as if it had nothing. The charts and
  // the next runs are extras: their own pages say what is wrong with them.
  // Past queries are work to continue; who does not see that list only misses their names.
  const unread = $derived(
    [home, me, alerts, live, running, failed, holds, requests, ...(opens("queries") ? [queries] : [])].filter(
      (q) => q.isError,
    ),
  );
  // Nothing is said to be missing before every list that is read has answered; one that is not read stays idle.
  const reading = $derived(
    [home, caps, me, alerts, live, running, failed, holds, requests, fires, boards, queries].some((q) => q.isLoading) ||
      [alerts, requests].some((q) => q.hasNextPage && !q.isError),
  );

  const mayBring = $derived(mayCreate("connection") || !sampleRefused(caps.data));
  const invited = $derived(holds.data === "none" && !mayBring);
  // What a sample install made so far is no start for who can load the rest; for others it is data like any other.
  const holdsData = $derived(holds.data === "some" || (holds.data === "begun" && sampleRefused(caps.data)));
  const firstDay = $derived(holds.data !== undefined && !holdsData && !invited);
  const manages = $derived(opens("access") || opens("settings"));
  const adds = $derived(
    TABLE_LOADS_SERVED && mayCreate("table")
      ? { path: "/catalog/__new-table", body: m.homeNoDataBody() }
      : mayCreate("connection")
        ? { path: "/catalog/__connect", body: m.homeConnectBody() }
        : undefined,
  );
  const page = (path: string) => consolePath(`/w/${encodeURIComponent(ws)}${path}`);

  type Part = { key: string; panel?: Panel };
  const parts = $derived.by((): Part[] => {
    const [first, second] = awake ? (board?.charts ?? []) : [];
    // A chart of another dashboard or query is another part: a tile keeps its last rows until the next are read.
    const chart = (panel: Panel | undefined): Part[] =>
      panel ? [{ key: JSON.stringify([board?.id, panel.id, panel.source]), panel }] : [];
    return [
      ...(recent.length ? [{ key: "continue" }] : []),
      ...chart(first),
      ...(next.length ? [{ key: "next" }] : []),
      ...chart(second),
      ...(now.length ? [{ key: "running" }] : []),
    ];
  });
  const starting = $derived(firstDay || invited);
  // The start is a row of its own, between what needs the person and the rest.
  const widths = $derived(partWidths(attention.length > 0 && !starting, parts.length));
  const FULL = { of12: 12, of18: 18 };
  const needsWidth = $derived(starting ? FULL : (widths[0] ?? FULL));
  const partWidth = (i: number) => widths[attention.length > 0 && !starting ? i + 1 : i] ?? FULL;

  /** Written through the CSSOM: `style-src 'self'` refuses a `style` attribute. */
  const wide =
    (w: { of12: number; of18: number }): Attachment<HTMLElement> =>
    (element) => {
      element.style.setProperty("--of12", String(w.of12));
      element.style.setProperty("--of18", String(w.of18));
    };

  function address(t: Target): string {
    if (t.kind === "alert") return resolve("/(app)/w/[ws]/alerts/[alert]", { ws, alert: t.alert });
    if (t.kind === "run") return resolve("/(app)/w/[ws]/jobs/[job]/runs/[run]", { ws, job: t.job, run: t.run });
    if (t.kind === "requests") return page("/access?tab=requests");
    return `${resolve("/(app)/w/[ws]/queries/[id]", { ws, id: t.query })}?${new URLSearchParams(t.at).toString()}`;
  }
  const opensTarget = (t: Target | undefined): t is Target =>
    t !== undefined && (t.kind !== "query" || opens("queries"));
  const hrefOf = (t: Target | undefined) => (opensTarget(t) ? address(t) : undefined);
  const ago = (at: string) => agoText(at, clock, locale());
  const began = (at: string) => agoStart(at, clock, locale());
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- address() and consolePath() resolve them -->
<div class="db-wide home">
  {#if home.isPending}
    <Loading lines={4} />
  {/if}
  {#if unread[0]}
    <ErrorState
      read
      error={unread[0].error}
      onRetry={() => {
        for (const q of unread) void q.refetch();
      }}
    />
  {/if}

  <div class="db-flow grid">
    {#if attention.length > 0}
      <section class="part" aria-labelledby="home-attention" {@attach wide(needsWidth)}>
        <h2 id="home-attention">{m.homeAttention()}</h2>
        <ul class="k-list needs" aria-labelledby="home-attention">
          {#each attention as row (row.id)}
            <ListRow
              name={row.what}
              line={row.why ? m.homeSince({ time: began(row.at), why: row.why }) : began(row.at)}
            >
              {#snippet end()}
                {#if opensTarget(row.target)}
                  {@const action = row.target.kind === "requests" ? m.homeDecide() : m.homeOpen()}
                  <a
                    class="k-btn k-btn--ghost"
                    href={address(row.target)}
                    aria-label={m.homeOpenNamed({ action, name: row.what })}
                  >
                    {action}
                  </a>
                {/if}
              {/snippet}
            </ListRow>
          {/each}
        </ul>
        {#if failed.data && failed.data.length > ROWS_SHOWN}
          <p class="more"><a href={page("/jobs?failing=1")}>{m.homeAllFailed()}</a></p>
        {/if}
        {#if toDecide.length > ROWS_SHOWN}
          <p class="more"><a href={page("/access?tab=requests")}>{m.homeAllRequests()}</a></p>
        {/if}
      </section>
    {/if}

    {#if firstDay}
      <div class="part" {@attach wide(FULL)}>
        <Empty title={manages ? m.homeNoData() : m.homeNoDataMine()} {...adds ? { body: adds.body } : {}} heading={2}>
          {#snippet actions()}
            {#if adds}<a class="k-btn k-btn--primary" href={page(adds.path)}>{m.homeAddData()}</a>{/if}
            <Lazy load={() => import("#lib/SampleData.svelte")}>
              {#snippet children(SampleData)}
                <SampleData {ws} editor={page("/sql")} quiet={adds !== undefined} brief />
              {/snippet}
            </Lazy>
          {/snippet}
        </Empty>
        {#if opens("sql") || opens("jobs") || manages}
          <section class="after" aria-labelledby="home-after">
            <h2 id="home-after">{m.homeAfter()}</h2>
            <ul class="k-list" aria-labelledby="home-after">
              {#if opens("sql")}
                <ListRow icon="code" name={m.homeAfterQuery()} href={page("/sql")} line={m.homeAfterQueryLine()} />
              {/if}
              {#if opens("jobs")}
                <ListRow icon="jobs" name={m.homeAfterJob()} href={page("/jobs")} line={m.homeAfterJobLine()} />
              {/if}
              {#if opens("access")}
                <ListRow icon="user" name={m.homeAfterShare()} href={page("/access")} line={m.homeAfterShareLine()} />
              {/if}
            </ul>
          </section>
        {/if}
      </div>
    {:else if invited}
      <div class="part" {@attach wide(FULL)}>
        <Empty title={m.homeInvited()} body={m.homeInvitedBody()} heading={2} />
        {#if own.length > 0}
          <section class="after" aria-labelledby="home-asked">
            <h2 id="home-asked">{m.homeAsked()}</h2>
            <ul class="k-list" aria-labelledby="home-asked">
              {#each own.slice(0, ROWS_SHOWN) as r (r.id)}
                <ListRow
                  name={(askedLevel(r.object, r.verbs) === "view" ? m.homeAskedRow : m.homeAskedOther)({
                    name: r.name,
                  })}
                  line={m.homeAskedLine({ time: began(r.created_at) })}
                />
              {/each}
            </ul>
          </section>
        {/if}
      </div>
    {/if}

    {#each parts as part, i (part.key)}
      {#if part.panel && board}
        {@const panel = part.panel}
        <div class="part" {@attach wide(partWidth(i))}>
          <Lazy load={() => import("#lib/dashboards/Tile.svelte")}>
            {#snippet children(Tile)}
              <Tile
                {ws}
                {panel}
                run={chartRuns.get(panel.id)}
                renewing={charts.isFetching && charts.data !== undefined}
                now={clock}
                retry={() => void charts.refetch()}
                hint={charts.isError ? m.homeChartFailed() : undefined}
                href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: board.id })}
                flow
              />
            {/snippet}
          </Lazy>
        </div>
      {:else if part.key === "continue"}
        <section class="part" aria-labelledby="home-continue" {@attach wide(partWidth(i))}>
          <h2 id="home-continue">{m.homeContinue()}</h2>
          <ul class="k-list" aria-labelledby="home-continue">
            {#each recent as row (row.id)}
              <ListRow
                icon={row.icon}
                name={row.title}
                href={hrefOf(row.target)}
                line={row.title === row.kind ? began(row.at) : m.homeKindAgo({ kind: row.kind, time: ago(row.at) })}
              />
            {/each}
          </ul>
        </section>
      {:else if part.key === "next"}
        <section class="part" aria-labelledby="home-next" {@attach wide(partWidth(i))}>
          <h2 id="home-next">{m.homeNext()}</h2>
          <ul class="k-list" aria-labelledby="home-next">
            {#each next as f (f.job_id)}
              <ListRow
                name={f.job_name}
                href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: f.job_id })}
                end={soonText(f.fire_time, clock, locale(), timeZone())}
              />
            {/each}
          </ul>
        </section>
      {:else if part.key === "running"}
        <section class="part" aria-labelledby="home-running" {@attach wide(partWidth(i))}>
          <h2 id="home-running">{m.homeRunning()}</h2>
          <ul class="k-list" aria-labelledby="home-running">
            {#each now as row (row.id)}
              <ListRow
                icon={row.icon}
                name={row.title}
                href={hrefOf(row.target)}
                line={row.on ? m.homeStateOn({ state: row.word, compute: row.on }) : row.word}
                end={row.since ? forText(clock - Date.parse(row.since), locale()) : undefined}
              />
            {/each}
          </ul>
          {#if opens("queries")}
            <p class="more"><a href={resolve("/(app)/w/[ws]/queries", { ws })}>{m.homeAllQueries()}</a></p>
          {/if}
        </section>
      {/if}
    {/each}
  </div>

  {#if !reading && !unread.length && !starting && !attention.length && !parts.length}
    <p class="help">{m.homeNothing()}</p>
  {/if}
</div>

<style>
  .grid:empty {
    display: none;
  }
  .part {
    grid-column: span var(--of12);
    min-width: 0;
    /* A row's line stands beside its name where its own part is wide. */
    container-type: inline-size;
  }
  h2 {
    display: flex;
    align-items: center;
    min-height: 36px;
    margin: 0;
    font: var(--t-section);
  }
  /* The start stands as close under the title as any first part. */
  .part > :global(.k-empty) {
    padding-top: 0;
  }
  /* The sample-data button stands beside the main one, and what it says takes the row below. */
  .part :global(.brief) {
    display: contents;
  }
  .part :global(.brief > :not(.go)) {
    flex: 1 0 100%;
    min-width: 0;
    max-width: 100%;
    margin: 0;
  }
  .after {
    margin-top: 32px;
  }
  .more {
    margin: 12px 0 0;
  }
  /* Why something needs the person, and what comes after the first table, is read whole. */
  .needs :global(.line),
  .after :global(.line) {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .grid :global(.db-panel-head h2 a) {
    color: inherit;
    text-decoration: none;
  }
  .grid :global(.db-panel-head h2 a:hover) {
    text-decoration: underline;
  }
  @media (max-width: 1099px) {
    .part {
      grid-column: span 12;
    }
  }
  @container (min-width: 1900px) {
    .grid {
      grid-template-columns: repeat(18, minmax(0, 1fr));
    }
    .part {
      grid-column: span var(--of18);
    }
  }
</style>
