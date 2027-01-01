<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Compute detail, `/w/{ws}/computes/{compute}` (wireframe compute.html):
     the state beside the name, up to five facts and the tabs right under them; Connect (PySpark, JDBC, Flight SQL, MCP
     snippets, no password); tabs Overview, Queries, Sessions (polled every 10 s while visible: no `session.changed` in
     phase 1), Workload (the engine's resource groups, polled the same way), Events and Settings; the open tab is in the
     address. A part whose routes the server does not answer yet is not shown (`served.ts`). An engine too old for a
     view says which version adds it (capabilities).
     Metrics is not designed yet; Logs is absent
     until the engine side is checked; Grants comes with the Share dialog (UI-F). -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, ifMatch } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import {
    badgeClass,
    detailTabs,
    healthText,
    idleCell,
    minutesText,
    price,
    refusalText,
    rights,
    rowAction,
    since,
    sizeLine,
    stateView,
    takesSessions,
    type Compute,
    type ComputeSession,
    type DetailTab,
  } from "#lib/computes/model.ts";
  import {
    computeCapabilitiesQuery,
    computeEventsQuery,
    computeQuery,
    computeSessionsQuery,
  } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { SERVED } from "#lib/computes/served.ts";
  import { clients, needsRoots, ROOTS_FILE, snippet, type Client } from "#lib/computes/snippets.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as shared from "#lib/i18n/gen/compute.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { workspaceIdQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab, tabHref } from "#lib/ui/tabs.ts";
  import Tabs from "#lib/ui/Tabs.svelte";

  // Code loaded when it is opened: the page stays inside its size budget (U5).
  const shareActions = () => import("#lib/share/ShareActions.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const reportsPanel = () => import("#lib/computes/ReportsPanel.svelte");
  const computeQueries = () => import("#lib/queries/ComputeQueries.svelte");
  const confirm = () => import("#lib/computes/Confirm.svelte");
  const workloadPanel = () => import("#lib/computes/WorkloadPanel.svelte");

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.compute ?? "");
  const compute = createQuery(() => computeQuery(ws, name));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const workspaceId = createQuery(() => ({ ...workspaceIdQuery(ws), enabled: SERVED.roots }));
  const caps = createQuery(() => ({
    ...computeCapabilitiesQuery(ws, name),
    enabled: compute.isSuccess && (SERVED.sessions || SERVED.workload),
  }));
  const client = useQueryClient();
  const c = $derived(compute.data);
  const missing = $derived(compute.error instanceof ApiError && compute.error.status === 404);

  $effect(() => getLive()?.watch(["compute.state"]));

  const list = $derived(resolve("/(app)/w/[ws]/computes", { ws }));
  // A tab that is not there (a part that is not served, the Workload of a registered compute) falls back to
  // Overview, also when it came from the address.
  const TABS = $derived(detailTabs(c));
  const tab = $derived(openTab(page.url, TABS));
  const tabLabel = (t: DetailTab) =>
    t === "overview"
      ? m.tabOverview()
      : t === "queries"
        ? m.queries()
        : t === "sessions"
          ? m.tabSessions()
          : t === "workload"
            ? m.tabWorkload()
            : t === "events"
              ? m.tabEvents()
              : t === "access"
                ? share.access()
                : m.tabSettings();

  // The page is visible: the sessions poll stops in a hidden tab (refetchIntervalInBackground: false).
  // Sessions and workload are read only while a member takes sessions.
  const running = $derived(c !== undefined && takesSessions(c.state));
  const registered = $derived(c?.backend === "registered");
  const sessionsView = $derived(caps.data?.views.sessions);
  // The Overview leaves out a card the engine cannot fill; the Sessions tab says why.
  const sessionsServed = $derived(sessionsView?.available ?? true);
  const sessionsOn = $derived(
    SERVED.sessions && running && !registered && sessionsServed && (tab === "overview" || tab === "sessions"),
  );
  const sessions = createQuery(() => computeSessionsQuery(ws, name, compute.isSuccess && sessionsOn));
  const events = createQuery(() => computeEventsQuery(ws, name, compute.isSuccess && tab === "events"));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(timer);
  });
  const time = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), timeStyle: "short" }).format(new Date(iso));
  const dateTime = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );

  // Connect
  const available = $derived(clients(c?.endpoints));
  let picked = $state<Client>("pyspark");
  const shownClient = $derived(available.includes(picked) ? picked : (available[0] ?? "pyspark"));
  const clientLabel = (k: Client) =>
    k === "pyspark"
      ? m.clientPyspark()
      : k === "jdbc"
        ? m.clientJdbc()
        : k === "flight_sql"
          ? m.clientFlightSql()
          : m.clientMcp();
  let copied = $state<string | undefined>();
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      return; // no clipboard: the snippet stays selectable text
    }
    copied = text;
    clearTimeout(copyTimer);
    copyTimer = setTimeout(() => (copied = undefined), 2000);
  }
  $effect(() => () => clearTimeout(copyTimer));

  /** The header's Connect: the Overview tab, then its Connect panel, scrolled to and focused. */
  async function showConnect() {
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    await goto(tabHref(page.url, "overview", "overview"), { replace: true, reset: false });
    await tick();
    const panel = document.getElementById("connect");
    panel?.scrollIntoView({ block: "start" });
    panel?.querySelector<HTMLElement>("button[aria-pressed=true]")?.focus();
  }

  // Lifecycle: Start at once, Stop and Delete after a confirm.
  // `asked` stays after the dialog closes, so that closing it gives the focus back.
  let asked = $state<"stop" | "delete" | undefined>();
  let asking = $state(false);
  function ask(verb: "stop" | "delete") {
    asked = verb;
    asking = true;
  }
  let failed = $state<{ verb: "start" | "stop" | "delete" | "close"; error: unknown } | undefined>();
  const lifecycle = createMutation(() => ({
    mutationFn: async (verb: "start" | "stop" | "delete") => {
      const params = { params: { path: { ws, compute: name } } };
      if (verb === "start") await api.POST("/api/v1/w/{ws}/computes/{compute}:start", params);
      else if (verb === "stop") await api.POST("/api/v1/w/{ws}/computes/{compute}:stop", params);
      // A delete names the generation read (If-Match): one made stale by a start or an edit is a 412, shown with
      // the page read again. It answers 204 and the compute is absent at once.
      else {
        if (!c) throw new Error("a delete before the compute was read");
        await api.DELETE("/api/v1/w/{ws}/computes/{compute}", {
          params: { ...params.params, header: ifMatch(c.generation) },
        });
      }
      return verb;
    },
    onMutate: () => (failed = undefined),
    onSuccess: async (verb: "start" | "stop" | "delete") => {
      asking = false;
      if (verb === "delete") await goto(resolve("/(app)/w/[ws]/computes", { ws }));
    },
    onError: (error: unknown, verb: "start" | "stop" | "delete") => {
      asking = false;
      failed = { verb, error };
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.computeAll(ws) }),
  }));
  const close = createMutation(() => ({
    mutationFn: async (s: ComputeSession) => {
      await api.POST("/api/v1/w/{ws}/computes/{compute}/sessions/{session}:close", {
        params: { path: { ws, compute: name, session: s.id } },
      });
    },
    onMutate: () => (failed = undefined),
    onError: (error: unknown) => (failed = { verb: "close", error }),
    onSettled: () => sessions.refetch(),
  }));
  /** What a person looks for first; the price only where the size has one, the running queries in its place elsewhere. */
  // The version, and why it is not the one the compute is set to.
  const engineText = (of: Compute) =>
    of.engine_fallback
      ? m.engineFallback({ setting: of.engine_setting, version: of.engine_version ?? of.engine_fallback })
      : (of.engine_version ?? of.engine_setting);
  const facts = $derived.by(() => {
    if (!c) return [];
    const perHour = price(sizes.data?.items.find((s) => s.name === c.size));
    const items = [{ label: m.size(), value: sizeLine(c.size, sizes.data?.items, locale()) }];
    if (perHour) items.push({ label: m.factPrice(), value: m.perHour({ price: perHour }) });
    else if (c.running_queries != null)
      items.push({
        label: m.queries(),
        value: m.queriesValue({ running: c.running_queries, queued: c.queued_queries ?? 0 }),
      });
    items.push({ label: m.factEngine(), value: engineText(c) });
    items.push({
      label: shared.stopsWhenIdle(),
      value:
        c.idle_timeout == null
          ? shared.idleNeverLong()
          : c.state === "running" && c.idle_stop_at
            ? idleCell(c, now)
            : shared.idleAfterLong({ duration: minutesText(Math.round(c.idle_timeout / 60), true) }),
    });
    if (c.running_since && c.state === "running")
      items.push({
        label: m.runningSince(),
        value: m.runningSinceValue({ time: time(c.running_since), duration: since(c.running_since, now) }),
      });
    return items;
  });
  const reason = (e: unknown) => (e instanceof ApiError ? e.message : String(e));
  const who = (s: ComputeSession) =>
    s.principal.agent
      ? m.sessionAgent({ name: s.principal.name })
      : s.job_run_id
        ? m.sessionJob({ name: s.principal.name })
        : s.principal.name;
</script>

<svelte:head><title>{missing ? m.notFoundTitle() : name} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  {#if missing}
    <PageHead title={m.notFoundTitle()} back={{ href: list, label: m.title() }} />
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="cpu">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]/computes", { ws })}>
          {m.backToList()}
        </a>{/snippet}
    </Empty>
  {:else if compute.isError}
    <PageHead title={name} back={{ href: list, label: m.title() }} />
    <ErrorState read error={compute.error} onRetry={() => compute.refetch()} />
  {:else if !c}
    <PageHead title={name} back={{ href: list, label: m.title() }} />
    <Loading lines={5} />
  {:else}
    {@const view = stateView(c.state)}
    {@const r = rights(c)}
    {@const action = rowAction(c)}
    <PageHead title={c.name} back={{ href: list, label: m.title() }}>
      {#snippet badge()}<span class={badgeClass(view.tone)}>{view.word}</span>{/snippet}
      {#snippet actions()}
        {#if available.length > 0}
          <button class="k-btn k-btn--primary" onclick={showConnect}>{m.connect()}</button>
        {/if}
        {#if action === "start"}
          <button class="k-btn" disabled={lifecycle.isPending} onclick={() => lifecycle.mutate("start")}>
            {m.start()}
          </button>
        {:else if action === "stop"}
          <button class="k-btn" disabled={lifecycle.isPending} onclick={() => ask("stop")}>{m.stop()}</button>
        {/if}
        <Lazy load={shareActions}>
          {#snippet children(ShareActions)}
            <ShareActions {ws} object={`compute/${c.id}`} name={c.name} />
          {/snippet}
        </Lazy>
        {#if r.manage}
          <MoreMenu name={c.name}>
            {#snippet items(close)}
              <button
                role="menuitem"
                class="danger"
                onclick={() => {
                  close();
                  ask("delete");
                }}
              >
                {m.deleteAction()}
              </button>
            {/snippet}
          </MoreMenu>
        {/if}
      {/snippet}
    </PageHead>
    <Facts items={facts} />
    <Tabs
      label={m.tabsLabel()}
      tabs={TABS.map((id) => ({
        id,
        label: tabLabel(id),
        count: id === "sessions" ? sessions.data?.items.length : undefined,
      }))}
      current={tab}
    />

    {#if c.start_refusal && (c.state === "stopped" || c.state === "failed")}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{refusalText(c.start_refusal)}</p>
      </div>
    {/if}
    {#if c.state === "unreachable"}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{m.unreachableNote({ reason: healthText(c.health_reason ?? "not_checked") })}</p>
      </div>
    {/if}
    {#if c.records_reason === "records_buffer_full"}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>{m.recordsBufferFullNote()}</p>
      </div>
    {/if}
    {#if c.managed_tables_reason}
      <div class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <p>
          {c.managed_tables_reason === "static_keys"
            ? m.managedTablesStaticKeysNote()
            : m.managedTablesEngineTooOldNote()}
        </p>
      </div>
    {/if}
    {#if failed}
      <ErrorState
        error={failed.error}
        title={failed.verb === "start"
          ? m.startFailed({ name: c.name, reason: reason(failed.error) })
          : failed.verb === "stop"
            ? m.stopFailed({ name: c.name, reason: reason(failed.error) })
            : undefined}
      />
    {/if}

    <div class="c-panel">
      {#if tab === "overview"}
        {#if c.endpoints && (available.length > 0 || c.endpoints_note)}
          {@const text = available.length > 0 ? snippet(shownClient, c.endpoints) : ""}
          <section class="k-panel" id="connect" aria-labelledby="connect-h">
            <div class="k-panel-head">
              <h2 id="connect-h">{m.connect()}</h2>
              <span class="muted">{m.connectNoPassword()}</span>
            </div>
            <div class="k-panel-body stack">
              {#if c.endpoints_note}
                <p class="muted">
                  {c.endpoints_note === "loopback_only"
                    ? m.endpointsLoopbackOnly()
                    : c.endpoints_note === "no_client_address"
                      ? m.endpointsNoClientAddress()
                      : c.endpoints_note === "not_registered"
                        ? m.endpointsNotRegistered()
                        : m.endpointsNotPublished()}
                </p>
              {/if}
              {#if available.length > 0 && needsRoots(c.endpoints)}
                <!-- computes section 10 "TLS in both forms": the install's roots, scoped to the one connection. -->
                <div class="row">
                  <p class="muted">{m.rootsNote({ file: ROOTS_FILE })}{SERVED.roots ? "" : ` ${m.rootsAsk()}`}</p>
                  {#if SERVED.roots}
                    <!-- eslint-disable svelte/no-navigation-without-resolve -- an API download (same-origin cookie), not a console route -->
                    <a
                      class="k-btn k-btn--sm"
                      href={workspaceId.data && `/api/v1/w/${encodeURIComponent(workspaceId.data)}/trust-roots.pem`}
                      download={ROOTS_FILE}
                    >
                      {m.rootsDownload()}
                    </a>
                    <!-- eslint-enable svelte/no-navigation-without-resolve -->
                  {/if}
                </div>
              {:else if available.length > 0 && c.endpoints.tls_root === "admin"}
                <p class="muted">{m.rootsAdmin()}</p>
              {/if}
              {#if available.length > 0}
                <div class="k-seg c-seg" role="group" aria-label={m.clientLabel()}>
                  {#each available as k (k)}
                    <button aria-pressed={shownClient === k} onclick={() => (picked = k)}>{clientLabel(k)}</button>
                  {/each}
                </div>
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <pre
                  class="k-code c-snippet"
                  tabindex="0"
                  aria-label={m.snippetLabel({ client: clientLabel(shownClient) })}>{text}</pre>
                <div class="row">
                  <button class="k-btn k-btn--sm" onclick={() => copy(text)}>
                    {copied === text ? m.copied() : m.copy()}
                  </button>
                  <span class="sr-only" aria-live="polite">{copied === text ? m.copied() : ""}</span>
                  <span class="muted">
                    {m.address()}
                    <code>
                      {shownClient === "pyspark"
                        ? c.endpoints.spark_connect
                        : shownClient === "mcp"
                          ? c.endpoints.mcp
                          : c.endpoints.flight_sql}
                    </code>
                  </span>
                </div>
              {/if}
              {#if c.state === "stopped"}<p class="muted">{m.notRunningNote()}</p>{/if}
            </div>
          </section>
        {/if}
      {/if}

      {#if SERVED.sessions && (tab === "sessions" || (tab === "overview" && sessionsServed))}
        <section class="k-panel k-panel--flush" aria-labelledby="sessions-h">
          <div class="k-panel-head">
            <h2 id="sessions-h">{m.sessionsLabel()}</h2>
            {#if sessions.data}<span class="muted">{sessions.data.items.length}</span>{/if}
          </div>
          {#if registered}
            <div class="k-panel-body k-panel-body--text"><p>{m.viewRegistered({ view: m.tabSessions() })}</p></div>
          {:else if !running}
            <div class="k-panel-body k-panel-body--text">
              <p>
                {c.state === "stopped" ? m.sessionsStopped() : m.viewNotRunning({ state: stateView(c.state).word })}
              </p>
            </div>
          {:else if sessionsView && !sessionsView.available}
            <div class="k-panel-body k-panel-body--text">
              <p>
                {sessionsView.since
                  ? m.viewTooOld({ view: m.tabSessions(), version: sessionsView.since })
                  : m.viewMissing({ view: m.tabSessions() })}
              </p>
            </div>
          {:else if sessions.isPending}
            <div class="k-panel-body k-panel-body--text"><Loading lines={3} /></div>
          {:else if sessions.isError}
            <div class="k-panel-body k-panel-body--text">
              <ErrorState read error={sessions.error} onRetry={() => sessions.refetch()} />
            </div>
          {:else if sessions.data.items.length === 0}
            <Empty title={m.sessionsEmptyTitle()} body={m.sessionsEmptyBody()} icon="user" />
          {:else}
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.sessionsLabel()}>
              <table class="k-grid k-grid--cards c-list">
                <thead>
                  <tr>
                    <th>{m.colPerson()}</th>
                    <th>{m.colClient()}</th>
                    <th class="c-opt">{m.colCatalog()}</th>
                    <th>{m.colIdleFor()}</th>
                    <th><span class="sr-only">{m.colActions()}</span></th>
                  </tr>
                </thead>
                <tbody>
                  {#each sessions.data.items as s (s.id)}
                    <tr>
                      <td class="lead" data-label={m.colPerson()}>{who(s)}</td>
                      <td data-label={m.colClient()}>{s.client_detail ?? s.client}</td>
                      <td class="c-opt" data-label={m.colCatalog()}>{s.catalog ?? "—"}</td>
                      <td data-label={m.colIdleFor()}>
                        {s.running || !s.idle_since ? m.sessionRunning() : since(s.idle_since, now)}
                      </td>
                      <td data-label={m.colActions()}>
                        {#if s.closable}
                          <button
                            class="k-btn k-btn--sm k-btn--ghost"
                            aria-label={m.endSessionName({ name: who(s) })}
                            disabled={close.isPending}
                            onclick={() => close.mutate(s)}
                          >
                            {m.endSession()}
                          </button>
                        {/if}
                      </td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </section>
      {/if}

      {#if tab === "queries"}
        <Lazy load={computeQueries} loading={Loading}>
          {#snippet children(ComputeQueries)}{#key c.id}<ComputeQueries
                {ws}
                compute={{ id: c.id, name: c.name }}
              />{/key}{/snippet}
        </Lazy>
      {/if}

      {#if tab === "workload"}
        <Lazy load={workloadPanel} loading={Loading}>
          {#snippet children(WorkloadPanel)}
            <WorkloadPanel {ws} compute={name} computeState={c.state} view={caps.data?.views.workload} />
          {/snippet}
        </Lazy>
      {/if}

      {#if tab === "access"}
        <Lazy load={accessTab} loading={Loading}>
          {#snippet children(AccessTab)}
            <AccessTab {ws} object="compute/{c.id}" name={c.name} />
          {/snippet}
        </Lazy>
      {/if}

      {#if tab === "events"}
        <section class="k-panel k-panel--flush" aria-labelledby="events-h">
          <div class="k-panel-head"><h2 id="events-h">{m.eventsLabel()}</h2></div>
          {#if events.isPending}
            <div class="k-panel-body k-panel-body--text"><Loading lines={3} /></div>
          {:else if events.isError}
            <div class="k-panel-body k-panel-body--text">
              <ErrorState read error={events.error} onRetry={() => events.refetch()} />
            </div>
          {:else if events.data.items.length === 0}
            <Empty title={m.eventsEmptyTitle()} body={m.eventsEmptyBody()} icon="hist" />
          {:else}
            <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
            <div class="k-grid-wrap k-grid-wrap--bare" tabindex="0" role="region" aria-label={m.eventsLabel()}>
              <table class="k-grid k-grid--cards c-list">
                <thead><tr><th>{m.colWhen()}</th><th>{m.colWhat()}</th><th class="c-opt">{m.colWho()}</th></tr></thead>
                <tbody>
                  {#each events.data.items as e (e.seq)}
                    <tr>
                      <td class="lead" data-label={m.colWhen()}><time datetime={e.at}>{dateTime(e.at)}</time></td>
                      <td data-label={m.colWhat()}><code>{e.reason}</code> {e.message}</td>
                      <td class="c-opt" data-label={m.colWho()}>{e.actor?.name ?? "—"}</td>
                    </tr>
                  {/each}
                </tbody>
              </table>
            </div>
          {/if}
        </section>
      {/if}

      {#if tab === "settings" && registered && rights(c).manage}
        <Lazy load={reportsPanel}>
          {#snippet children(ReportsPanel)}
            {#key `${ws}/${name}`}<ReportsPanel {ws} compute={name} />{/key}
          {/snippet}
        </Lazy>
      {/if}

      {#if tab === "settings"}
        <section class="k-panel" aria-labelledby="settings-h">
          <div class="k-panel-head"><h2 id="settings-h">{m.tabSettings()}</h2></div>
          <div class="k-panel-body stack">
            <dl class="kv">
              <dt>{m.size()}</dt>
              <dd>{sizeLine(c.size, sizes.data?.items, locale())}</dd>
              <dt>{shared.stopsWhenIdle()}</dt>
              <dd>
                {c.idle_timeout == null ? shared.idleNever() : minutesText(Math.round(c.idle_timeout / 60), true)}
              </dd>
              <dt>{m.engineChannel()}</dt>
              <dd>{c.engine_fallback ? engineText(c) : c.engine_setting}</dd>
              <dt>{m.kind()}</dt>
              <dd>{c.kind}</dd>
              <dt>{m.backend()}</dt>
              <dd>
                {c.backend === "local"
                  ? m.backendLocal()
                  : c.backend === "docker"
                    ? m.backendDocker()
                    : m.backendOther({ backend: c.backend })}
              </dd>
            </dl>
            {#if r.manage}
              <div class="row">
                <a class="k-btn" href={resolve("/(app)/w/[ws]/computes/[compute]/edit", { ws, compute: c.name })}>
                  {m.settingsEdit()}
                </a>
              </div>
            {/if}
          </div>
        </section>
      {/if}
    </div>

    {#if asked}
      <Lazy load={confirm}>
        {#snippet children(Confirm)}
          {#if asked === "stop"}
            <Confirm
              bind:open={asking}
              title={m.stopTitle({ name: c.name })}
              action={m.stop()}
              busy={lifecycle.isPending}
              onconfirm={() => lifecycle.mutate("stop")}
            >
              {#if c.running_queries}<p>{m.stopRunning({ count: c.running_queries })}</p>{/if}
              <p>{m.stopBody()}</p>
            </Confirm>
          {:else}
            <Confirm
              bind:open={asking}
              title={m.deleteTitle({ name: c.name })}
              action={m.deleteAction()}
              danger
              busy={lifecycle.isPending}
              typed={c.name}
              typedLabel={m.deleteConfirmLabel()}
              onconfirm={() => lifecycle.mutate("delete")}
            >
              <p>{m.deleteBody()}</p>
            </Confirm>
          {/if}
        {/snippet}
      </Lazy>
    {/if}
  {/if}
</div>
