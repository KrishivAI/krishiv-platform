<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One pipeline, `/w/{ws}/pipelines/{id}`: its tables, its last updates and, beside it, its settings. `?tab=`
     opens another view, `?version=` one version. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { badgeClass } from "#lib/computes/badge.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as jobText from "#lib/i18n/gen/jobs.ts";
  import * as copyText from "#lib/i18n/gen/pipelines-copy.ts";
  import * as flow from "#lib/i18n/gen/pipelines-flow.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as t from "#lib/i18n/gen/pipelines-page.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { atText, nextText } from "#lib/jobs/when.ts";
  import { loadPart } from "#lib/nav.ts";
  import { heldText } from "#lib/pipelines/flow-text.ts";
  import { managedBy, type Pipeline } from "#lib/pipelines/model.ts";
  import {
    copiesQuery,
    graphQuery,
    idAt,
    keepPipeline,
    liveRunsQuery,
    pausePipeline,
    pipelineQuery,
    pipelinesKey,
    restorePipeline,
    resumePipeline,
    runPipeline,
    triggersQuery,
    versionsQuery,
  } from "#lib/pipelines/queries.ts";
  import { going, type PipelineRun } from "#lib/pipelines/runs.ts";
  import { nextRun } from "#lib/pipelines/triggers.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { openTab } from "#lib/ui/tabs.ts";

  const ws = $derived(page.params.ws ?? "");
  /** Its id or its name. */
  const at = $derived(page.params.pipeline ?? "");
  const client = useQueryClient();
  const pipeline = createQuery(() => pipelineQuery(ws, at));
  // Nothing read before stays once the server says there is no such pipeline (any more), nor beside the page.
  const missing = $derived(pipeline.error instanceof ApiError && pipeline.error.status === 404);
  const p = $derived(missing ? undefined : pipeline.data);
  const known = $derived(idAt(at, p));
  const id = $derived(known ?? "");
  const versions = createInfiniteQuery(() => ({ ...versionsQuery(ws, id), enabled: !!known }));
  const runs = createInfiniteQuery(() => ({ ...liveRunsQuery(ws, id), enabled: !!known }));
  // Kept until the next page is asked for again: the runs under way are read anew meanwhile, which ends the error.
  let moreBroke = $state.raw<{ id: string; error: unknown }>();
  $effect(() => {
    if (runs.isFetchNextPageError) moreBroke = { id, error: runs.error };
  });
  const moreError = $derived(moreBroke?.id === id ? moreBroke.error : undefined);
  const runList = $derived(runs.data?.pages.flatMap((r) => r.items) ?? []);
  const last = $derived(runList[0]);
  const me = createQuery(() => meQuery());
  const project = $derived(p ? managedBy(p) : undefined);
  const editable = $derived(p !== undefined && !p.deleted_at && project === undefined);
  const read = $derived(versions.data?.pages.flatMap((v) => v.items));

  // The server says whether a pipeline runs, waits or is paused only once it is deployed.
  const deployed = $derived(p?.state !== undefined && !p.deleted_at);
  // The version that runs may be older than the versions read so far: the graph names it then.
  const listed = $derived(read?.find((v) => v.state === "live" || v.state === "diverged")?.number);
  const graph = createQuery(() => ({
    ...graphQuery(ws, id),
    enabled: deployed && read !== undefined && listed === undefined,
  }));
  const live = $derived(listed ?? (deployed ? graph.data?.version : undefined));
  const held = $derived(heldText(p?.state));
  const triggers = createQuery(() => ({ ...triggersQuery(ws, id), enabled: deployed }));
  // The copies people made of it to test a change; one cannot be copied again.
  const copies = createInfiniteQuery(() => ({ ...copiesQuery(ws, id), enabled: deployed && !p?.copy }));
  const copyList = $derived(copies.data?.pages.flatMap((c) => c.items) ?? []);
  const own = $derived(copyList.find((c) => c.owner.id === me.data?.id));
  const next = $derived(nextRun(triggers.data?.triggers ?? []));

  // What the page opens with: its code is asked for with the page, not after the updates are read.
  const overview = () => import("#lib/pipelines/Overview.svelte");
  void loadPart(overview).catch(() => undefined);
  const jobList = () => import("#lib/jobs/JobList.svelte");
  const settingsList = () => import("#lib/pipelines/PipelineSettings.svelte");

  const shown = $derived(page.url.searchParams.get("version"));
  const tab = $derived.by(() => {
    // An address with a version and no tab is that version's.
    if (shown !== null && !page.url.searchParams.has("tab")) return "versions";
    return openTab(page.url, ["updates", "schedule", "versions", "settings"]);
  });
  const path = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: at }));
  const viewTitle = $derived(
    tab === "schedule"
      ? t.seeSchedule()
      : tab === "versions"
        ? t.seeVersions()
        : tab === "settings"
          ? t.seeSettings()
          : undefined,
  );
  /** A copy's page has no lists and no settings beside it. */
  const copyPage = $derived(viewTitle === undefined ? p?.copy : undefined);
  showSection("left", () => (copyPage ? undefined : { label: jobText.title(), body: jobs }));
  showSection("right", () => (p && !copyPage ? { label: m.tabSettings(), body: settings, phone: true } : undefined));

  /** The list stands beside the page: no way back to it above the title. */
  const beside = new MediaQuery("(min-width: 1024px)", true);
  const loc = $derived(locale());
  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  const lead = $derived.by(() => {
    if (!p || p.deleted_at) return undefined;
    if (!deployed) return editable ? t.leadNotLive() : t.leadNotLiveRead();
    if (held) return held.note;
    const said: string[] = [];
    if (going(last)) said.push(t.leadBusy());
    // Only an update of every table says something about the pipeline as a whole.
    else if (last?.state === "completed" && last.all_datasets && last.ended_at)
      said.push(t.leadUpdated({ time: atText(last.ended_at, now, loc) }));
    if (next) said.push(t.leadNext({ time: nextText(next.at, next.zone, now, loc) }));
    return said.join(" ") || undefined;
  });

  // What is sent, and for which pipeline: the page can show another one before the answer comes.
  type Of = { ws: string; id: string };
  type Done = { run?: PipelineRun; now?: Pipeline };
  type Verb = "restore" | "run" | "pause" | "resume";
  let failed = $state.raw<{ verb: Verb; error: unknown } | undefined>();
  let queued = $state<string | undefined>();
  let confirming = $state(false);
  let asked = $state(false);
  let copying = $state(false);
  let askedCopy = $state(false);
  // The page stays when another pipeline is chosen beside it, or gets this name: what was asked and said is about the one before.
  $effect.pre(() => {
    void [ws, at, id];
    untrack(() => {
      failed = queued = undefined;
      confirming = asked = copying = askedCopy = false;
    });
  });
  const isShown = (of: Of) => of.ws === ws && of.id === id;

  const runKey = retryKey();
  const holdKey = retryKey();
  const act = createMutation(() => ({
    mutationFn: async ({ verb, ...of }: Of & { verb: Verb }): Promise<Done> => {
      if (verb === "run") return { run: await runPipeline(of.ws, of.id, {}, runKey.headers(of)) };
      if (verb === "restore") return { now: await restorePipeline(of.ws, of.id) };
      const send = verb === "pause" ? pausePipeline : resumePipeline;
      return { now: await send(of.ws, of.id, holdKey.headers({ verb, ...of })) };
    },
    onMutate: () => {
      failed = queued = undefined;
    },
    onSuccess: (done: Done, sent: Of & { verb: Verb }) => {
      if (sent.verb === "run") runKey.done();
      else if (sent.verb !== "restore") holdKey.done();
      if (done.now) keepPipeline(client, sent.ws, done.now);
      if (done.run && isShown(sent)) queued = done.run.id;
    },
    onError: (error: Error, sent: Of & { verb: Verb }) => {
      if (isShown(sent)) failed = { verb: sent.verb, error };
    },
    onSettled: (_: Done | undefined, __: Error | null, sent: Of & { verb: Verb }) =>
      client.invalidateQueries({
        queryKey: sent.verb === "run" ? [...pipelinesKey(sent.ws), sent.id, "runs"] : pipelinesKey(sent.ws),
      }),
  }));
  const send = (verb: Verb) => act.mutate({ verb, ws, id });
  const failedTitle = (verb: Verb) =>
    verb === "run"
      ? t.updateFailed()
      : verb === "pause"
        ? flow.pauseFailed()
        : verb === "resume"
          ? flow.resumeFailed()
          : p?.copy
            ? copyText.backFailed()
            : l.restoreFailed({ name: p?.name ?? "" });

  // A pipeline that got a new owner starts again only when that owner says so.
  const resumable = $derived(
    editable && (p?.state === "paused" || (p?.state === "awaiting_owner" && p.owner.id === me.data?.id)),
  );
  const editor = $derived(resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: at }));
  const list = $derived(resolve("/(app)/w/[ws]/pipelines", { ws }));
  const remove = () => (confirming = asked = true);
</script>

<svelte:head><title>{p?.name ?? l.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

{#snippet jobs()}
  <Lazy load={jobList} loading={Loading}>
    {#snippet children(JobList)}<JobList
        {ws}
        current={known ?? at}
        pipelines
        failing={last?.state === "failed"}
      />{/snippet}
  </Lazy>
{/snippet}

{#snippet settings()}
  {#if p}
    {@const of = p}
    <Lazy load={settingsList} loading={Loading}>
      {#snippet children(PipelineSettings)}
        <PipelineSettings
          {ws}
          pipeline={of}
          me={me.data?.id}
          triggers={triggers.data?.triggers}
          {live}
          {editable}
          view={(to) => `${path}?tab=${to}`}
        />
      {/snippet}
    </Lazy>
  {/if}
{/snippet}

{#snippet badge()}
  {#if project}<span class="k-badge">{m.managed()}</span>{/if}
  {#if held && deployed}<span class={badgeClass(held.tone)}>{held.word}</span>{/if}
{/snippet}

<!-- eslint-disable svelte/no-navigation-without-resolve -- resolved above -->
{#snippet actions()}
  {#if p?.deleted_at}
    <button class="k-btn k-btn--primary" disabled={act.isPending} onclick={() => send("restore")}>{l.restore()}</button>
  {:else if p}
    {#if editable}
      <MoreMenu name={p.name}>
        {#snippet items(close: () => void)}
          <!-- A copy has its name from the pipeline, and only a person starts its updates. -->
          {#if !p.copy}
            <a role="menuitem" href="{path}?tab=settings" onclick={close}>{m.rename()}</a>
            {#if own}
              <a
                role="menuitem"
                href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: own.id })}
                onclick={close}
              >
                {copyText.openYours()}
              </a>
            {:else if deployed && copies.isSuccess}
              <button
                role="menuitem"
                onclick={() => {
                  close();
                  copying = askedCopy = true;
                }}
              >
                {copyText.start()}
              </button>
            {/if}
          {/if}
          {#if deployed && p.state === "active" && !p.copy}
            <button
              role="menuitem"
              disabled={act.isPending}
              onclick={() => {
                close();
                send("pause");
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
              remove();
            }}
          >
            {l.remove()}
          </button>
        {/snippet}
      </MoreMenu>
    {/if}
    <a class={["k-btn", editable && !deployed && "k-btn--primary"]} href={editor}>
      {editable ? t.change() : t.seeFiles()}
    </a>
    {#if resumable}
      <button class="k-btn k-btn--primary" disabled={act.isPending} onclick={() => send("resume")}>
        {flow.resume()}
      </button>
    {:else if deployed && !held}
      <button class="k-btn k-btn--primary" disabled={act.isPending} onclick={() => send("run")}>{t.updateNow()}</button>
    {/if}
  {/if}
{/snippet}

{#snippet said()}
  <div role="status">
    {#if queued}
      <p class="k-callout jb-said">
        {t.updateQueued()}
        <a href={resolve("/(app)/w/[ws]/pipelines/[pipeline]/runs/[run]", { ws, pipeline: id, run: queued })}>
          {t.openUpdate()}
        </a>
      </p>
    {/if}
    {#if p?.deleted_at && !copyPage}
      <p>{m.deletedOn({ time: atText(p.deleted_at, now, loc) })} {m.deleteBack()}</p>
    {/if}
  </div>
  {#if failed}<ErrorState error={failed.error} title={failedTitle(failed.verb)} />{/if}
{/snippet}

<div class="k-page">
  {#if p && viewTitle}
    <PageHead title={viewTitle} back={{ href: path, label: p.name }} />
  {:else if !copyPage}
    <PageHead
      title={missing ? m.notFoundTitle() : (p?.name ?? l.title())}
      back={beside.current ? undefined : { href: list, label: m.backToList() }}
      {lead}
      {badge}
      {actions}
      bar
    />
  {/if}

  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()}>
      {#snippet actions()}<a class="k-btn" href={list}>{m.backToList()}</a>{/snippet}
    </Empty>
  {:else if pipeline.isError && !p}
    <ErrorState read error={pipeline.error} onRetry={() => void pipeline.refetch()} />
  {:else if !p}
    <Loading lines={6} />
  {:else}
    {#if !copyPage}{@render said()}{/if}

    {#if copyPage}
      {@const copy = copyPage}
      {#if runs.isPending}
        <Loading lines={6} />
      {:else if runs.isError && runList.length === 0}
        <ErrorState read error={runs.error} onRetry={() => void runs.refetch()} />
      {:else}
        {#key p.id}
          <Lazy load={() => import("#lib/pipelines/CopyPage.svelte")} loading={Loading}>
            {#snippet children(CopyPage)}
              <CopyPage
                {ws}
                pipeline={p}
                {copy}
                me={me.data?.id}
                {deployed}
                {editable}
                runs={runList}
                {now}
                busy={act.isPending}
                {badge}
                {actions}
                {said}
                onrun={() => send("run")}
                onrestore={() => send("restore")}
              />
            {/snippet}
          </Lazy>
        {/key}
      {/if}
    {:else if tab === "updates"}
      {#if p.description}<p class="pp-about">{p.description}</p>{/if}
      {#if project}
        <p>
          {m.managedNote()} <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{m.managedLink()}</a>
          <code>{project}</code>
        </p>
      {/if}
      {#if runs.isPending}
        <Loading lines={4} />
      {:else if runs.isError && runList.length === 0}
        <ErrorState read error={runs.error} onRetry={() => void runs.refetch()} />
      {:else}
        {#if runs.isError && !runs.isFetchNextPageError && runs.error !== moreError}
          <ErrorState error={runs.error} title={t.updatesStale()} onRetry={() => void runs.refetch()} />
        {/if}
        <Lazy load={overview} loading={Loading}>
          {#snippet children(Overview)}
            {#key p.id}
              <Overview
                {ws}
                pipeline={id}
                me={me.data?.id}
                {deployed}
                runs={runList}
                {now}
                more={runs.hasNextPage
                  ? {
                      busy: runs.isFetchingNextPage,
                      failed: moreError,
                      read: () => {
                        moreBroke = undefined;
                        void runs.fetchNextPage();
                      },
                    }
                  : undefined}
              />
            {/key}
          {/snippet}
        </Lazy>
      {/if}
      {#if copyList.length > 0}
        <Lazy load={() => import("#lib/pipelines/Copies.svelte")}>
          {#snippet children(Copies)}<Copies {ws} pipeline={p} me={me.data?.id} {now} />{/snippet}
        </Lazy>
      {/if}
    {:else if tab === "settings"}
      {#key p.id}
        <Lazy load={() => import("#lib/pipelines/Settings.svelte")} loading={Loading}>
          {#snippet children(Settings)}
            <Settings {ws} pipeline={p} me={me.data?.id} {editable} ondelete={remove} />
          {/snippet}
        </Lazy>
      {/key}
    {:else if tab === "schedule"}
      {#key p.id}
        <Lazy load={() => import("#lib/pipelines/Schedule.svelte")} loading={Loading}>
          {#snippet children(Schedule)}
            <Schedule {ws} pipeline={id} {editable} {deployed} managed={project !== undefined} />
          {/snippet}
        </Lazy>
      {/key}
    {:else if shown !== null}
      {#key `${p.id} ${shown}`}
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
    {#if askedCopy}
      {#await import("#lib/pipelines/NewCopy.svelte") then { default: NewCopy }}
        <NewCopy {ws} pipeline={p} bind:open={copying} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
    {#if asked}
      {#await import("#lib/pipelines/DeletePipeline.svelte") then { default: DeletePipeline }}
        <DeletePipeline {ws} pipeline={p} me={me.data?.id} bind:open={confirming} />
      {:catch error}
        <ErrorState {error} onRetry={() => location.reload()} />
      {/await}
    {/if}
  {/if}
</div>

<style>
  .pp-about {
    max-width: var(--w-text);
    color: var(--text-2);
    overflow-wrap: anywhere;
  }
</style>
