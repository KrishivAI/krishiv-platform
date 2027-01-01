<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One pipeline, `/w/{ws}/pipelines/{id}`: what it is, its runs, its versions and its settings.
     `?version=` opens one version, `?stream=` one table that it reads live. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { LIVE_CHANGES_SERVED } from "#lib/catalog/served.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { heldText } from "#lib/pipelines/flow-text.ts";
  import { going, type PipelineRun } from "#lib/pipelines/runs.ts";
  import { nextRun } from "#lib/pipelines/triggers.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as flow from "#lib/i18n/gen/pipelines-flow.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as streamText from "#lib/i18n/gen/pipelines-streams.ts";
  import * as runText from "#lib/i18n/gen/pipelines-runs.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import * as share from "#lib/i18n/gen/share-tab.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { managedBy } from "#lib/pipelines/model.ts";
  import {
    graphQuery,
    liveRunsQuery,
    pausePipeline,
    pipelineQuery,
    pipelinesKey,
    restorePipeline,
    resumePipeline,
    runPipeline,
    runQuery,
    triggersQuery,
    versionsQuery,
  } from "#lib/pipelines/queries.ts";
  import { runStateText } from "#lib/pipelines/runs-text.ts";
  import Runs from "#lib/pipelines/Runs.svelte";
  import {
    listAnswer,
    listedBy,
    stoppedIn,
    stoppedQuery,
    streamHref,
    streamsQuery,
    TAB_PARTS,
  } from "#lib/pipelines/streams.ts";
  import { slotsAtStake, type SlotAtStake } from "#lib/pipelines/slots.ts";
  import { principalText } from "#lib/pipelines/people.ts";
  import { LIVE_POLL_MS, startedText } from "#lib/queries/live.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab, tabHref } from "#lib/ui/tabs.ts";
  import Tabs from "#lib/ui/Tabs.svelte";

  const ws = $derived(page.params.ws ?? "");
  const id = $derived(page.params.pipeline ?? "");
  const client = useQueryClient();
  const pipeline = createQuery(() => pipelineQuery(ws, id));
  const versions = createInfiniteQuery(() => versionsQuery(ws, id));
  const runs = createInfiniteQuery(() => liveRunsQuery(ws, id));
  const last = $derived(runs.data?.pages[0]?.items[0]);
  const me = createQuery(() => meQuery());
  const p = $derived(pipeline.data);
  const missing = $derived(pipeline.error instanceof ApiError && pipeline.error.status === 404);
  const project = $derived(p ? managedBy(p) : undefined);
  const editable = $derived(p !== undefined && !p.deleted_at && project === undefined);
  const known = $derived(versions.data?.pages.flatMap((v) => v.items));

  // The server says whether a pipeline runs, waits or is paused only once it is deployed.
  const deployed = $derived(p?.state !== undefined && !p.deleted_at);
  const never = $derived(p !== undefined && p.state === undefined);
  // The version that runs may be older than the versions read so far: the graph names it then.
  const listed = $derived(known?.find((v) => v.state === "live" || v.state === "diverged")?.number);
  const graph = createQuery(() => ({
    ...graphQuery(ws, id),
    enabled: deployed && known !== undefined && listed === undefined,
  }));
  const live = $derived(listed ?? (deployed ? graph.data?.version : undefined));
  const held = $derived(heldText(p?.state));
  const triggers = createQuery(() => ({ ...triggersQuery(ws, id), enabled: deployed }));
  const next = $derived(nextRun(triggers.data?.triggers ?? []));
  const byLag = $derived(triggers.data?.triggers.some((t) => t.trigger.kind === "target_lag") === true);

  const by = $derived(LIVE_CHANGES_SERVED ? listedBy(p) : undefined);
  const streams = createInfiniteQuery(() => ({ ...streamsQuery(ws, by ?? ""), enabled: by !== undefined }));
  const failed = createQuery(() => ({ ...stoppedQuery(ws, by ?? ""), enabled: by !== undefined }));
  const read = $derived(streams.data?.pages.flatMap((s) => s.items) ?? []);
  const fromList = $derived(listAnswer(streams.data?.pages));
  const stopped = $derived(stoppedIn(fromList, failed.data));
  // Either answer tells of every table when it is complete and not left over from before an error.
  const all = $derived((failed.data?.complete && !failed.isError) || (fromList?.complete && !streams.isError));
  const unchecked = $derived(!all && !failed.isPending && !streams.isPending);
  const stream = $derived(page.url.searchParams.get("stream"));
  // The address asks for it also where all tables were removed.
  const reads = $derived(
    LIVE_CHANGES_SERVED && (read.length > 0 || streams.hasNextPage || page.url.searchParams.get("tab") === "streams"),
  );

  const views = $derived([
    ...(deployed ? [{ id: "graph" as const, label: flow.tabGraph() }] : []),
    { id: "runs" as const, label: runText.tabRuns() },
    ...(reads ? [{ id: "streams" as const, label: share.liveChanges() }] : []),
    { id: "versions" as const, label: m.tabVersions() },
    { id: "schedule" as const, label: flow.tabSchedule() },
    { id: "settings" as const, label: m.tabSettings() },
  ]);
  const firstTab = $derived(deployed ? "graph" : "runs");
  const shown = $derived(page.url.searchParams.get("version"));
  const tab = $derived.by(() => {
    // An address with a version and no tab is that version's.
    if (shown !== null && !page.url.searchParams.has("tab")) return "versions";
    return openTab(page.url, [firstTab, ...views.map((v) => v.id)]);
  });

  const lastRun = createQuery(() => ({
    ...runQuery(ws, id, last?.id ?? ""),
    enabled: last !== undefined && tab === "graph",
    refetchInterval: (q: { state: { data?: PipelineRun } }) => (going(q.state.data) ? LIVE_POLL_MS : false),
  }));

  const restore = createMutation(() => ({
    mutationFn: () => restorePipeline(ws, id),
    onSuccess: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));

  const runKey = retryKey();
  const run = createMutation(() => ({
    mutationFn: (of: { ws: string; id: string }) => runPipeline(of.ws, of.id, {}, runKey.headers(of)),
    onSuccess: async (started, of) => {
      runKey.done();
      await goto(
        resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws: of.ws, pipeline: of.id, run: started.id }),
      );
    },
    onSettled: (_done, _error, of) => client.invalidateQueries({ queryKey: [...pipelinesKey(of.ws), of.id, "runs"] }),
  }));

  // A database keeps its log for a paused pipeline that reads its changes: the server wants that confirmed.
  let atStake = $state.raw<SlotAtStake[]>([]);
  let pausing = $state(false);
  const holdKey = retryKey();
  const hold = createMutation(() => ({
    mutationFn: (of: { ws: string; id: string; pause: boolean; slot?: string }) =>
      of.pause
        ? pausePipeline(of.ws, of.id, holdKey.headers(of), of.slot)
        : resumePipeline(of.ws, of.id, holdKey.headers(of)),
    onError: (error) => {
      const held = slotsAtStake(error);
      if (held.length === 0) return;
      atStake = held;
      pausing = true;
    },
    onSuccess: (now, of) => {
      holdKey.done();
      pausing = false;
      client.setQueryData(pipelineQuery(of.ws, of.id).queryKey, now);
    },
    onSettled: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));
  // A pipeline that got a new owner starts again only when that owner says so.
  const resumable = $derived(
    editable && (p?.state === "paused" || (p?.state === "awaiting_owner" && p.owner.id === me.data?.id)),
  );

  let confirming = $state(false);
  let asked = $state(false);
  const now = Date.now();
  const time = (at: string) => startedText(at, now, locale());
  const nextText = $derived.by(() => {
    if (held) return flow.nextRunPaused();
    if (next) return time(next);
    return byLag ? flow.nextRunLag() : flow.nextRunNone();
  });
  const streamList = $derived(tabHref(page.url, "streams", firstTab, TAB_PARTS));
  const editor = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: id }));
  const list = $derived(resolve("/(app)/w/[ws]/pipelines", { ws }));
</script>

<svelte:head><title>{p?.name ?? l.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="pipe">
      {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines", { ws })}>
          {m.backToList()}
        </a>{/snippet}
    </Empty>
  {:else if pipeline.isError && !p}
    <ErrorState error={pipeline.error} onRetry={() => void pipeline.refetch()} title={l.title()} />
  {:else if !p}
    <Loading lines={6} />
  {:else}
    <PageHead title={p.name} back={{ href: list, label: m.backToList() }}>
      {#snippet badge()}{#if project}<span class="k-badge">{m.managed()}</span>{/if}
        {#if held && deployed}<span class={badgeClass(held.tone)}>{held.word}</span>{/if}{/snippet}
      {#snippet actions()}
        {#if p.deleted_at}
          <button class="k-btn k-btn--primary" disabled={restore.isPending} onclick={() => restore.mutate()}>
            {l.restore()}
          </button>
        {:else}
          <!-- eslint-disable svelte/no-navigation-without-resolve -- resolved above, or the same page with another tab -->
          {#if resumable}
            <button
              class="k-btn k-btn--primary"
              disabled={hold.isPending}
              onclick={() => hold.mutate({ ws, id, pause: false })}
            >
              {flow.resume()}
            </button>
          {:else if deployed && !held}
            <button class="k-btn k-btn--primary" disabled={run.isPending} onclick={() => run.mutate({ ws, id })}>
              {runText.run()}
            </button>
          {/if}
          {#if editable}
            {#if !deployed}<a class="k-btn k-btn--primary" href={editor}>{m.edit()}</a>{/if}
            <MoreMenu name={p.name}>
              {#snippet items(close: () => void)}
                {#if deployed}<a role="menuitem" href={editor} onclick={close}>{m.edit()}</a>{/if}
                <a role="menuitem" href={tabHref(page.url, "settings", firstTab, TAB_PARTS)} onclick={close}>
                  {m.rename()}
                </a>
                {#if deployed && p.state === "active"}
                  <button
                    role="menuitem"
                    disabled={hold.isPending}
                    onclick={() => {
                      close();
                      hold.mutate({ ws, id, pause: true });
                    }}
                  >
                    {flow.pause()}
                  </button>
                {/if}
                <button
                  role="menuitem"
                  class="danger"
                  onclick={() => {
                    close();
                    confirming = asked = true;
                  }}
                >
                  {l.remove()}
                </button>
              {/snippet}
            </MoreMenu>
          {:else}
            <a class="k-btn" href={editor}>{l.openEditor()}</a>
          {/if}
          <!-- eslint-enable svelte/no-navigation-without-resolve -->
        {/if}
      {/snippet}
    </PageHead>
    {#if p.description}<p class="pp-about">{p.description}</p>{/if}
    {#if p.deleted_at}<p role="status">{m.deletedOn({ time: time(p.deleted_at) })} {m.deleteBack()}</p>{/if}
    {#if restore.isError}<ErrorState error={restore.error} />{/if}
    {#if run.isError}<ErrorState error={run.error} title={runText.runFailed()} />{/if}
    {#if hold.isError && !pausing && slotsAtStake(hold.error).length === 0}
      <ErrorState error={hold.error} title={hold.variables?.pause ? flow.pauseFailed() : flow.resumeFailed()} />
    {/if}
    {#if deployed && held?.note}<p role="status">{held.note}</p>{/if}
    {#if project}
      <p>
        {m.managedNote()} <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.managedLink()}</a>
        <code>{project}</code>
      </p>
    {/if}
    <Facts
      items={[
        { label: m.factsOwner(), value: principalText(p.owner, me.data?.id) },
        { label: m.factsVersion(), value: String(p.current_version) },
        // Five facts at most: when it last changed gives way to the next run.
        ...(triggers.data ? [] : [{ label: m.factsChanged(), value: time(p.updated_at) }]),
        ...(live !== undefined
          ? [{ label: m.factsLive(), value: String(live), help: m.factsLiveHelp() }]
          : never
            ? [{ label: m.factsLive(), value: m.notDeployed(), help: m.factsLiveHelp() }]
            : []),
        ...(last
          ? [
              {
                label: runText.lastRun(),
                value: `${runStateText(last.state)}, ${time(last.started_at ?? last.queued_at)}`,
              },
            ]
          : []),
        ...(triggers.data ? [{ label: flow.nextRun(), value: nextText }] : []),
      ]}
    />
    <Tabs label={m.viewsLabel()} tabs={views} current={tab} drops={TAB_PARTS} />
    {#if stopped[0] && tab !== "streams"}
      <p class="k-callout k-callout--err" role="status">
        <Icon name="err" />
        <span>
          {stopped.length === 1
            ? streamText.brokenOne({ table: stopped[0].source_object })
            : all
              ? streamText.brokenMany({ count: stopped.length })
              : streamText.brokenSome({ count: stopped.length })}
          {#if unchecked}{streamText.unchecked()}{/if}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page with another tab -->
          <a href={stopped.length === 1 ? streamHref(page.url, stopped[0].id) : streamList}>
            {streamText.brokenLink()}
          </a>
        </span>
      </p>
    {:else if unchecked && tab !== "streams"}
      <p class="k-callout k-callout--warn" role="status">
        <Icon name="warn" />
        <span>
          {streamText.unchecked()}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- this page with another tab -->
          <a href={streamList}>{streamText.uncheckedLink()}</a>
        </span>
      </p>
    {/if}
    {#if tab === "settings"}
      {#key p.id}
        <Lazy load={() => import("#lib/pipelines/Settings.svelte")} loading={Loading}>
          {#snippet children(Settings)}
            <Settings {ws} pipeline={p} me={me.data?.id} {editable} ondelete={() => (confirming = asked = true)} />
          {/snippet}
        </Lazy>
      {/key}
    {:else if tab === "graph"}
      <Lazy load={() => import("#lib/pipelines/Split.svelte")} loading={Loading}>
        {#snippet children(Split)}
          <Split {ws} pipeline={id} run={lastRun.data}>
            <Lazy load={() => import("#lib/pipelines/Flow.svelte")} loading={Loading}>
              {#snippet children(Flow)}
                <Flow {ws} pipeline={id} refreshes={lastRun.data?.refreshes ?? []} />
              {/snippet}
            </Lazy>
          </Split>
        {/snippet}
      </Lazy>
    {:else if tab === "schedule"}
      {#key p.id}
        <Lazy load={() => import("#lib/pipelines/Schedule.svelte")} loading={Loading}>
          {#snippet children(Schedule)}
            <Schedule {ws} pipeline={id} {editable} {deployed} managed={project !== undefined} />
          {/snippet}
        </Lazy>
      {/key}
    {:else if tab === "streams" && stream !== null}
      {#key stream}
        <Lazy load={() => import("#lib/pipelines/StreamView.svelte")} loading={Loading}>
          {#snippet children(StreamView)}
            <StreamView {ws} pipeline={p.id} id={stream} me={me.data?.id} {editable} back={streamList} />
          {/snippet}
        </Lazy>
      {/key}
    {:else if tab === "streams"}
      <Lazy load={() => import("#lib/pipelines/Streams.svelte")} loading={Loading}>
        {#snippet children(Streams)}
          <Streams {ws} pipeline={p.id} />
        {/snippet}
      </Lazy>
    {:else if tab === "runs"}
      <Runs {ws} pipeline={id} me={me.data?.id} undeployed={never} />
    {:else if shown !== null}
      {#key shown}
        <Lazy load={() => import("#lib/pipelines/VersionView.svelte")} loading={Loading}>
          {#snippet children(VersionView)}
            <VersionView {ws} pipeline={id} number={Number(shown)} {editable} />
          {/snippet}
        </Lazy>
      {/key}
    {:else}
      <Lazy load={() => import("#lib/pipelines/Versions.svelte")} loading={Loading}>
        {#snippet children(Versions)}
          <Versions {ws} pipeline={id} me={me.data?.id} />
        {/snippet}
      </Lazy>
    {/if}
    {#if atStake.length > 0}
      {#await import("#lib/pipelines/PauseSlots.svelte") then { default: PauseSlots }}
        <PauseSlots
          name={p.name}
          slots={atStake}
          busy={hold.isPending}
          error={hold.error}
          bind:open={pausing}
          onconfirm={(slot) => hold.mutate({ ws, id, pause: true, slot })}
        />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
    {#if asked}
      {#await import("#lib/pipelines/DeletePipeline.svelte") then { default: DeletePipeline }}
        <DeletePipeline {ws} pipeline={p} bind:open={confirming} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
  {/if}
</div>

<style>
  .pp-about {
    max-width: var(--w-text);
    margin-bottom: var(--space-4);
    color: var(--muted);
    overflow-wrap: anywhere;
  }
</style>
