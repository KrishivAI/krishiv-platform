<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The page of one compute: how a program connects to it, who is connected, its engine and limits, and what happened
     to it. Its size, its idle stop and Stop are in the list (`ComputeDetails.svelte`); Start is here too, as the code is
     here only while the compute runs. What the server cannot tell is left out: who did something, and the address of a
     compute that does not run. -->
<script lang="ts">
  import "#lib/frame/row-details.css";
  import "./computes.css";
  import { tick } from "svelte";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { managesQuery } from "#lib/access/manages.ts";
  import { api, ApiError, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import * as m from "#lib/i18n/gen/compute-page.ts";
  import * as computes from "#lib/i18n/gen/computes.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as b from "#lib/i18n/gen/share-button.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { nameText } from "#lib/jobs/when.ts";
  import { DEFAULT_FILTERS, filterSearch } from "#lib/queries/model.ts";
  import { capabilitiesQuery, workspaceIdQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import ListRow from "#lib/ui/ListRow.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab } from "#lib/ui/tabs.ts";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { healthText, refusalText, rights, rowAction, takesSessions, type ComputeSession } from "./model.ts";
  import { engineText, happened, limitTexts, pageLine, sessionLine } from "./page-words.ts";
  import { computeCapabilitiesQuery, computeEventsQuery, computeQuery, computeSessionsQuery } from "./queries.ts";
  import { whyText } from "./rows.ts";
  import { clients, needsRoots, ROOTS_FILE, snippet, type Client } from "./snippets.ts";

  // Code loaded when it is opened.
  const shareActions = () => import("#lib/share/ShareActions.svelte");
  const reportsPanel = () => import("./ReportsPanel.svelte");
  const workloadPanel = () => import("./WorkloadPanel.svelte");
  const engineWindow = () => import("./EngineWindow.svelte");
  const confirm = () => import("./Confirm.svelte");

  let { ws, name }: { ws: string; name: string } = $props();

  const client = useQueryClient();
  const compute = createQuery(() => computeQuery(ws, name));
  const c = $derived(compute.data);
  const missing = $derived(compute.error instanceof ApiError && compute.error.status === 404);
  const registered = $derived(c?.backend === "registered");
  const r = $derived(c && rights(c));
  const running = $derived(c !== undefined && takesSessions(c.state));
  const list = $derived(resolve("/(app)/w/[ws]/computes", { ws }));
  $effect(() => getLive()?.watch(["compute.state"]));

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(timer);
  });

  const caps = createQuery(() => ({ ...computeCapabilitiesQuery(ws, name), enabled: compute.isSuccess }));
  const views = $derived(caps.data?.views);
  const may = createQuery(() => capabilitiesQuery(ws));
  const sessionsOn = $derived(running && !registered && (views?.sessions?.available ?? true));
  const sessions = createQuery(() => computeSessionsQuery(ws, name, sessionsOn));
  const events = createQuery(() => computeEventsQuery(ws, name, compute.isSuccess));
  const all = $derived(happened(events.data?.items ?? []));
  const FEW = 10;
  let more = $state(false);
  const rows = $derived(more ? all : all.slice(0, FEW));
  const queries = $derived(
    resolve("/(app)/w/[ws]/queries", { ws }) +
      filterSearch({
        ...DEFAULT_FILTERS,
        person: (may.data?.monitor?.length ?? 0) > 0 ? "everyone" : "me",
        compute: name,
      }),
  );

  const endpoints = $derived(c?.endpoints ?? undefined);
  const programs = $derived(clients(endpoints));
  const program = $derived(programs.length > 0 ? openTab(page.url, programs as [Client, ...Client[]]) : undefined);
  const code = $derived(endpoints && program ? snippet(program, endpoints) : undefined);
  /** A local process and a container get a port at each start; a router's address, with its one port, stays. */
  const moves = $derived(!registered && program !== "mcp" && endpoints !== undefined && endpoints.port === null);
  const roots = $derived(needsRoots(endpoints) && program !== "mcp");
  const workspaceId = createQuery(() => ({ ...workspaceIdQuery(ws), enabled: roots }));
  const programName = (p: Client) =>
    p === "pyspark" ? "PySpark" : p === "jdbc" ? "JDBC" : p === "flight_sql" ? m.python() : m.agent();
  /** Why an address is missing, or from where it works. */
  const addressNote = $derived.by(() => {
    switch (c?.endpoints_note) {
      case null:
      case undefined:
        return undefined;
      case "loopback_only":
        return computes.endpointsLoopbackOnly();
      case "no_client_address":
        return computes.endpointsNoClientAddress();
      case "not_registered":
        return computes.endpointsNotRegistered();
      default:
        return computes.endpointsNotPublished();
    }
  });

  let said = $state("");
  /** The page's address, shown to copy by hand when it could not be copied. */
  let byHand = $state("");
  let quiet: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(quiet));
  async function copy(text: string, failed: () => void) {
    byHand = "";
    said = "";
    clearTimeout(quiet);
    // On a server opened without https the browser has no clipboard at all, which throws here too.
    try {
      await navigator.clipboard.writeText(text);
      said = m.copied();
      quiet = setTimeout(() => (said = ""), 2000);
    } catch {
      failed();
    }
  }
  function copyLink() {
    const address = page.url.origin + page.url.pathname;
    void copy(address, () => (byHand = address));
  }

  const object = $derived(c ? `compute/${c.id}` : "");
  const manages = createQuery(() => ({ ...managesQuery(ws, object), enabled: object !== "", retry: false }));
  function share() {
    const to = new URL(page.url.href);
    to.searchParams.set("share", "1");
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(to.pathname + to.search, { replace: true, reset: false });
  }
  let shown = $state<HTMLElement>();
  const toMenu = () => shown?.querySelector<HTMLElement>(".k-page-head .actions > :last-child > button")?.focus();

  let changing = $state(false);
  let asked = $state(false);
  let asking = $state(false);
  const remove = createMutation(() => ({
    mutationFn: async () => {
      if (!c) return;
      await api.DELETE("/api/v1/w/{ws}/computes/{compute}", {
        params: { path: { ws, compute: name }, header: ifMatch(c.generation) },
      });
    },
    onSuccess: () => goto(resolve("/(app)/w/[ws]/computes", { ws })),
    onSettled: () => {
      asking = false;
      return client.invalidateQueries({ queryKey: keys.computeAll(ws) });
    },
  }));
  const mayStart = $derived(c !== undefined && rowAction(c) === "start");
  const start = createMutation(() => ({
    mutationFn: async () => {
      await api.POST("/api/v1/w/{ws}/computes/{compute}:start", { params: { path: { ws, compute: name } } });
    },
    onSettled: async () => {
      await client.invalidateQueries({ queryKey: keys.computeAll(ws) });
      await tick();
      // The button that had the focus is gone.
      if (document.activeElement === document.body) toMenu();
    },
  }));
  let groups = $state(false);
  const end = createMutation(() => ({
    mutationFn: async (s: ComputeSession) => {
      await api.POST("/api/v1/w/{ws}/computes/{compute}/sessions/{session}:close", {
        params: { path: { ws, compute: name, session: s.id } },
      });
    },
    onSettled: () => sessions.refetch(),
  }));

  const facts = $derived.by(() => {
    if (!c) return [];
    const limits = limitTexts(c.limits, locale());
    return [
      [
        m.engine(),
        c.engine_fallback
          ? computes.engineFallback({ setting: c.engine_setting, version: c.engine_version ?? c.engine_fallback })
          : engineText(c),
      ],
      [m.queriesAtOnce(), limits.concurrency],
      [m.memoryPerQuery(), limits.memoryGib],
      [m.timeLimit(), limits.timeLimitMin],
    ] as const;
  });
  const title = $derived(missing ? m.notFoundTitle() : name);
  const back = $derived({ href: list, label: computes.title() });
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

{#snippet actions()}
  {#if c}
    {#if code}
      <button class="k-btn k-btn--primary" onclick={() => void copy(code, () => (said = m.copyFailed()))}>
        {m.copyCode()}
      </button>
    {:else if mayStart}
      <button class="k-btn k-btn--primary" disabled={start.isPending} onclick={() => start.mutate()}>
        {computes.start()}
      </button>
    {/if}
    <MoreMenu {name}>
      {#snippet items(close)}
        {#if manages.data === true}
          <button role="menuitem" onclick={() => (close(), share())}>{b.share()}</button>
        {/if}
        <button role="menuitem" onclick={() => (close(), copyLink())}>{b.copyLink()}</button>
        {#if r?.manage}
          <button role="menuitem" class="danger" onclick={() => (close(), (asked = true), (asking = true))}>
            {m.deleteAction()}
          </button>
        {/if}
      {/snippet}
    </MoreMenu>
  {/if}
{/snippet}

<div class="k-page k-measure" bind:this={shown}>
  {#if missing}
    <PageHead {title} {back} />
    <Empty {title} body={m.notFoundBody()} icon="cpu" />
  {:else if !c}
    <PageHead {title} {back} />
    {#if compute.isError}
      <ErrorState read error={compute.error} onRetry={() => void compute.refetch()} />
    {:else}
      <Loading lines={6} />
    {/if}
  {:else}
    <PageHead {title} {back} lead={pageLine(c, now, locale())} bar {actions} />
    <p class="c-said" role="status">{said}</p>
    {#if byHand}
      <label class="k-field">
        <span class="k-label">{b.copyFailed()}</span>
        <input class="k-input" readonly value={byHand} onfocus={(e) => e.currentTarget.select()} />
      </label>
    {/if}
    {#if start.isError && mayStart}<ErrorState error={start.error} title={m.startRefused({ name })} />{/if}
    {#if remove.isError}<ErrorState error={remove.error} title={m.deleteFailed()} />{/if}
    {#if c.state === "failed" && c.last_failure}
      <p>{whyText(c.last_failure.reason)}</p>
      <details>
        <summary>{m.support()}</summary>
        <p><code>{c.last_failure.reason}</code> {c.last_failure.message}</p>
      </details>
    {:else if c.state === "failed" && c.start_refusal}
      <p>{refusalText(c.start_refusal)}</p>
    {/if}
    {#if c.state === "unreachable"}
      <p>{computes.unreachableNote({ reason: healthText(c.health_reason ?? "not_checked") })}</p>
    {/if}
    {#if c.records_reason === "records_buffer_full"}<p>{computes.recordsBufferFullNote()}</p>{/if}

    <section class="k-part" aria-labelledby="connect-h">
      <h2 id="connect-h">{m.connect()}</h2>
      {#if code && program}
        {#if programs.length > 1}
          <Tabs
            label={m.clients()}
            tabs={programs.map((p) => ({ id: p, label: programName(p) }))}
            current={program}
            drops={["share"]}
          />
        {/if}
        {#if roots}
          {#if workspaceId.data}
            <p>
              {m.rootsFirst()}
              <!-- eslint-disable svelte/no-navigation-without-resolve -- an address of the API -->
              <a href="/api/v1/w/{encodeURIComponent(workspaceId.data)}/trust-roots.pem" download={ROOTS_FILE}>
                {m.rootsDownload({ file: ROOTS_FILE })}
              </a>
              <!-- eslint-enable svelte/no-navigation-without-resolve -->
            </p>
          {:else if workspaceId.isError}
            <p>{m.rootsAsk({ file: ROOTS_FILE })}</p>
          {/if}
        {:else if endpoints?.tls_root === "admin"}
          <p>{computes.rootsAdmin()}</p>
        {/if}
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <pre class="c-code" tabindex="0" aria-label={m.codeLabel({ client: programName(program) })}>{code}</pre>
        <p class="muted">
          {m.tokenHolds()} <a href={resolve("/(app)/me/tokens")}>{m.tokenYours()}</a>.
          {#if c.state === "stopped"}{m.startsIt()}{/if}
        </p>
        {#if moves}<p class="muted">{m.addressMoves()}</p>{/if}
        {#if addressNote}<p class="muted">{addressNote}</p>{/if}
      {:else if addressNote}
        <p>{addressNote}</p>
      {:else}
        <p>{running ? m.noAddress() : m.codeWhenRunning()}</p>
      {/if}
    </section>

    {#if sessionsOn && !sessions.isPending}
      <section class="k-part" aria-labelledby="connected-h">
        <h2 id="connected-h">{m.connected()}</h2>
        {#if end.isError}<ErrorState error={end.error} title={m.endFailed()} />{/if}
        {#if sessions.isError && !sessions.data}
          <ErrorState read error={sessions.error} onRetry={() => void sessions.refetch()} />
        {:else if sessions.data?.items.length}
          <ul class="k-list">
            {#each sessions.data.items as s (s.id)}
              {#snippet close()}
                {#if s.closable}
                  <button
                    class="k-btn k-btn--sm"
                    aria-label={m.endName({ name: s.principal.name })}
                    disabled={end.isPending}
                    onclick={() => end.mutate(s)}
                  >
                    {m.end()}
                  </button>
                {/if}
              {/snippet}
              <ListRow name={s.principal.name} line={sessionLine(s, now)} end={close} />
            {/each}
          </ul>
        {:else}
          <p class="muted">{m.nobody()}</p>
        {/if}
      </section>
    {/if}

    {#if registered}
      {#if r?.manage}
        <Lazy load={reportsPanel}>
          {#snippet children(ReportsPanel)}<ReportsPanel {ws} compute={name} />{/snippet}
        </Lazy>
      {/if}
    {:else}
      <section class="k-part" aria-labelledby="engine-h">
        <div class="k-part-head">
          <h2 id="engine-h">{m.engineAndLimits()}</h2>
          {#if r?.manage}
            <button class="k-btn k-btn--ghost" onclick={() => (changing = true)}>{m.change()}</button>
          {/if}
        </div>
        <dl class="rd-set">
          {#each facts as [label, value] (label)}<div>
              <dt>{label}</dt>
              <dd>{value}</dd>
            </div>{/each}
        </dl>
      </section>
    {/if}

    <section class="k-part" aria-labelledby="happened-h">
      <div class="k-part-head">
        <h2 id="happened-h">{m.happened()}</h2>
        <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with its own query string -->
        <a class="k-btn k-btn--ghost" href={queries}>{m.itsQueries()}</a>
      </div>
      {#if events.isPending}
        <Loading lines={3} />
      {:else if events.isError && !events.data}
        <ErrorState read error={events.error} onRetry={() => void events.refetch()} />
      {:else if rows.length === 0}
        {#if !registered}<p class="muted">{m.nothingHappened()}</p>{/if}
      {:else}
        <ul class="k-list">
          {#each rows as h (h.id)}
            <ListRow name={h.text} line={nameText(h.at, now, locale())} />
          {/each}
        </ul>
        {#if all.length > rows.length}
          <button class="k-btn k-btn--ghost" onclick={() => (more = true)}>{m.showMore()}</button>
        {/if}
      {/if}
    </section>

    <!-- The platform writes these groups itself: for support and the curious, so closed, and not read before it opens. -->
    {#if running && !registered && views?.workload?.available}
      <details class="k-part c-groups" bind:open={groups}>
        <summary><h2>{m.groups()}</h2></summary>
        {#if groups}
          <Lazy load={workloadPanel}>
            {#snippet children(WorkloadPanel)}<WorkloadPanel {ws} compute={name} />{/snippet}
          </Lazy>
        {/if}
      </details>
    {/if}

    <Lazy load={shareActions}>
      {#snippet children(ShareActions)}<ShareActions {ws} {object} {name} onclosed={toMenu} />{/snippet}
    </Lazy>
    {#if changing}
      <Lazy load={engineWindow}>
        {#snippet children(EngineWindow)}
          <EngineWindow {ws} compute={c} onclose={() => (changing = false)} />
        {/snippet}
      </Lazy>
    {/if}
    {#if asked}
      <Lazy load={confirm}>
        {#snippet children(Confirm)}
          <Confirm
            bind:open={asking}
            title={m.deleteTitle({ name })}
            action={m.deleteAction()}
            danger
            busy={remove.isPending}
            typed={name}
            typedLabel={m.deleteConfirm()}
            onconfirm={() => remove.mutate()}
          >
            <p>{registered ? m.deleteRegistered() : m.deleteBody()}</p>
            <!-- The server keeps `default` for the compute that setup makes, also after that one is gone. -->
            {#if name === "default"}<p>{m.deleteDefault()}</p>{/if}
          </Confirm>
        {/snippet}
      </Lazy>
    {/if}
  {/if}
</div>

<style>
  .c-said:empty {
    display: none;
  }
  .c-groups > summary {
    width: fit-content;
    cursor: pointer;
  }
  .c-groups h2 {
    display: inline;
    font: var(--t-section);
  }
  @media (pointer: coarse), (max-width: 767px) {
    .c-groups > summary {
      min-height: 44px;
      align-content: center;
    }
  }
  .c-code {
    margin: 0;
    padding: var(--space-3) 0;
    overflow-wrap: anywhere;
    white-space: pre-wrap;
  }
</style>
