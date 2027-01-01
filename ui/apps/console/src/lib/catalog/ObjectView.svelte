<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An object's page under its head: its facts, then its tabs, each filled only by what the API answers. Overview has
     the comment, changed on the version shown (If-Match; a 412 is "Changed since you opened it"), the first rows of a
     sample, run only when asked, and what the object is connected to. The other views are a chunk each. The tab is
     kept in the address (`?tab=`). Lineage (LineageView, its own chunk) and Rename and Drop (ObjectActions, its own
     chunk) are for tables and views, once `LINEAGE_SERVED`. -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { ago } from "#lib/ago.ts";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { readsQuery } from "#lib/access/manages.ts";
  import { ApiError } from "#lib/api/client.ts";
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as s from "#lib/i18n/gen/states.ts";
  import * as t from "#lib/i18n/gen/tablestats.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { catalogKeys as keys } from "#lib/catalog/keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import ReadError from "./ReadError.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Facts from "#lib/ui/Facts.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Tabs from "#lib/ui/Tabs.svelte";
  import { openTab, tabHref } from "#lib/ui/tabs.ts";
  import { addressOf } from "./address.ts";
  import { CERTIFIABLE } from "./certification.ts";
  import { queryable } from "./kindnames.ts";
  import {
    branchable,
    HAS_COLUMNS,
    HAS_LINEAGE,
    keepsVersions,
    nameParts,
    SAMPLED,
    setComment,
    UPDATED,
  } from "./objects.ts";
  import { isDefined } from "./definition.ts";
  import { metricDefinition } from "./metricview.ts";
  import { LINEAGE_SERVED } from "./served.ts";
  import type { DropAnswer } from "#lib/lineage/lineage.ts";
  import { objectQuery, ownerQuery, ownerText } from "./queries.ts";
  import { rowCount, statsQuery } from "./tablestats.ts";

  let { ws, id, ondropped }: { ws: string; id: string; ondropped?: () => void } = $props();

  const client = useQueryClient();
  // What the drop answered. The object itself is gone, so its page is not read again.
  let dropped = $state.raw<DropAnswer>();
  const object = createQuery(() => ({ ...objectQuery(ws, id), enabled: dropped === undefined, retry: false }));
  const o = $derived(object.data);
  const owner = createQuery(() => ownerQuery(ws, o));
  const isMetricView = $derived(o?.kind === "metric_view");
  const isTable = $derived(o?.kind === "table");

  const hasLineage = $derived(LINEAGE_SERVED && HAS_LINEAGE.includes(o?.kind ?? ""));
  // The page is told of a drop only while this view is on it: a late answer says nothing about the object shown then.
  let left = false;
  onDestroy(() => (left = true));
  function gone(answer: DropAnswer, schema: string) {
    dropped = answer;
    if (!left) ondropped?.();
    // Whatever was read of the workspace's objects is read again when it is next shown; the open list now.
    void client.invalidateQueries({ queryKey: ["w", ws, "object"], refetchType: "none" });
    void client.invalidateQueries({ queryKey: keys.objects(ws, schema) });
  }

  const LABELS = {
    files: m.tabFiles,
    overview: m.tabOverview,
    updates: m.tabUpdates,
    definition: m.tabDefinition,
    columns: m.tabColumns,
    sample: m.tabSample,
    history: m.tabHistory,
    health: t.tabHealth,
    branches: m.tabBranches,
    lineage: m.tabLineage,
    grants: m.tabGrants,
    details: m.tabDetails,
  };
  type Tab = keyof typeof LABELS;
  const kind = $derived(o?.kind ?? "");
  // A volume opens on its files: they are what it is for.
  const shown = $derived<Record<Tab, boolean>>({
    files: kind === "volume",
    overview: true,
    updates: UPDATED.includes(kind),
    definition: isMetricView || isDefined(kind),
    columns: HAS_COLUMNS.includes(kind) && !(isMetricView && o?.columns === undefined),
    sample: SAMPLED.includes(kind),
    history: isTable,
    health: isTable,
    branches: isTable && branchable(o?.details),
    lineage: hasLineage,
    grants: true,
    details: true,
  });
  const ids = $derived((Object.keys(LABELS) as Tab[]).filter((id) => shown[id]) as [Tab, ...Tab[]]);
  const tab = $derived(openTab(page.url, ids));
  const tabs = $derived(
    ids.map((id) => ({ id, label: LABELS[id](), ...(id === "columns" && { count: o?.columns?.length ?? 0 }) })),
  );
  const toTab = (id: Tab) => tabHref(page.url, id, ids[0], ["prefix"]);
  let sampleRun = $state<string>();

  const when = $derived(
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }),
  );
  const dateText = (iso: string) => {
    const t = Date.parse(iso);
    return Number.isFinite(t) ? when.format(t) : iso;
  };
  // "2 minutes ago" stays true while the page is open.
  let now = $state(Date.now());
  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(tick);
  });

  // Rows and size as the last commit recorded them; a table whose statistics cannot be read shows neither.
  const stats = createInfiniteQuery(() => ({ ...statsQuery(ws, id), enabled: isTable, retry: false }));
  const last = $derived(stats.data?.pages[0]?.items[0]);
  /** What a metric view reads, as far as the person may see it. */
  const sources = $derived(isMetricView ? (metricDefinition(o?.details, o?.columns)?.source?.objects ?? []) : []);
  const WHY = { missing: t.rowsMissing, deletes: t.rowsDeletes, inconsistent: t.rowsInconsistent };
  const measured = $derived.by(() => {
    if (!last) return [];
    const count = rowCount(last);
    return [
      "rows" in count
        ? { label: m.factRows(), value: new Intl.NumberFormat(locale()).format(count.rows) }
        : { label: m.factRows(), value: m.factUnknown(), help: WHY[count.unknown]() },
      last.total_bytes == null
        ? { label: m.factSize(), value: m.factUnknown(), help: t.sizeUnknown() }
        : { label: m.factSize(), value: dataBytes(last.total_bytes, locale()) },
    ];
  });
  // A commit changes the data without changing the object: the later of the two is when the table last changed.
  const updated = $derived(
    o && last && Date.parse(last.committed_at) > Date.parse(o.updated_at) ? last.committed_at : (o?.updated_at ?? ""),
  );
  // What the person may do with the data; nothing is claimed while the answer is out or when it fails.
  const reads = createQuery(() => ({
    ...readsQuery(ws, o && queryable(o.kind) ? `${o.kind}/${o.id}` : ""),
    retry: false,
  }));
  const facts = $derived(
    o
      ? [
          ...measured,
          { label: m.factUpdated(), value: updatedAgo },
          { label: m.factOwner(), value: ownerText(owner, o.owner) },
          ...(reads.isSuccess ? [{ label: m.factYouCan(), value: reads.data ? m.canRead() : m.canSee() }] : []),
        ]
      : [],
  );
  const schemaParts = $derived(nameParts(o?.full_name ?? "").slice(0, -1));

  // The comment, changed on the version it was read at when the edit began: the object may be read again meanwhile.
  let editVersion = 0;
  let editing = $state(false);
  let draft = $state("");
  let saving = $state(false);
  let commentError = $state<unknown>();
  let saved = $state(false);
  function startEdit() {
    if (!o) return;
    draft = o.comment ?? "";
    editVersion = o.version;
    commentError = undefined;
    saved = false;
    editing = true;
  }
  async function save() {
    if (!o) return;
    saving = true;
    commentError = undefined;
    try {
      const next = await setComment(ws, o.id, editVersion, draft.trim() === "" ? null : draft);
      client.setQueryData(keys.object(ws, o.id), next);
      editing = false;
      saved = true;
    } catch (e) {
      commentError = e;
    } finally {
      saving = false;
    }
  }
  const changed = $derived(commentError instanceof ApiError && commentError.status === 412);
  async function reload() {
    const read = await object.refetch();
    if (!read.isSuccess) return;
    editVersion = read.data.version;
    commentError = undefined;
  }

  // Loaded when first shown.
  const filesView = () => import("./FilesView.svelte");
  const sampleView = () => import("./SampleView.svelte");
  const metricView = () => import("./MetricView.svelte");
  const definitionView = () => import("./DefinitionView.svelte");
  const columnsView = () => import("./ColumnsView.svelte");
  const detailsView = () => import("./DetailsView.svelte");
  const historyView = () => import("./HistoryView.svelte");
  const updatesView = () => import("./UpdatesView.svelte");
  const healthView = () => import("./HealthView.svelte");
  const branchesView = () => import("./BranchesView.svelte");
  const certificationNote = () => import("./CertificationNote.svelte");
  const accessTab = () => import("#lib/share/AccessTab.svelte");
  const lineageView = () => import("#lib/lineage/LineageView.svelte");
  const droppedView = () => import("#lib/lineage/Dropped.svelte");
  const objectActions = () => import("#lib/lineage/ObjectActions.svelte");
</script>

{#snippet timeAgo(iso: string)}
  <time datetime={iso} title={dateText(iso)}>{ago(iso, locale(), now)}</time>
{/snippet}
{#snippet updatedAgo()}{@render timeAgo(updated)}{/snippet}

{#if dropped}
  <Lazy load={droppedView} loading={Loading}>
    {#snippet children(Dropped)}
      {#if dropped}<Dropped {ws} {dropped} />{/if}
    {/snippet}
  </Lazy>
{:else if object.isPending}
  <Loading />
{:else if object.isError}
  <ReadError {ws} error={object.error} onRetry={() => object.refetch()} />
{:else if o}
  <div aria-busy={owner.isLoading}><Facts items={facts} /></div>
  {#if hasLineage}
    <Lazy load={objectActions} loading={Loading}>
      {#snippet children(ObjectActions)}
        <ObjectActions {ws} {o} ondropped={(answer) => gone(answer, o.schema_id)} />
      {/snippet}
    </Lazy>
  {/if}
  <Tabs label={m.tabsLabel()} {tabs} current={tab} drops={["prefix"]} />

  <section class="o-panel" aria-label={LABELS[tab]()}>
    {#if tab === "overview"}
      <div class="o-cols">
        <div class="o-main">
          {#if CERTIFIABLE.includes(o.kind)}
            {@const object = `${o.kind}/${o.id}`}
            <Lazy load={certificationNote}>
              {#snippet children(CertificationNote)}<CertificationNote {ws} {object} {dateText} />{/snippet}
            </Lazy>
          {/if}
          <section class="k-panel" aria-labelledby="o-about">
            <div class="k-panel-head">
              <h2 id="o-about">{m.about()}</h2>
              {#if !editing}
                <button class="k-btn k-btn--sm o-end" type="button" onclick={startEdit}>
                  {m.commentEdit()}
                </button>
              {/if}
            </div>
            <div class="k-panel-body">
              {#if editing}
                <form
                  class="o-comment"
                  onsubmit={(e) => {
                    e.preventDefault();
                    void save();
                  }}
                >
                  <label for="o-comment">{m.commentLabel()}</label>
                  <textarea id="o-comment" class="k-textarea" rows="2" bind:value={draft}></textarea>
                  <div class="o-actions">
                    <button class="k-btn" type="submit" disabled={saving}>{m.commentSave()}</button>
                    <button class="k-btn k-btn--ghost" type="button" onclick={() => (editing = false)}>
                      {s.cancel()}
                    </button>
                  </div>
                </form>
                {#if commentError}
                  <ErrorState error={commentError} onRetry={changed ? reload : save} />
                {/if}
              {:else}
                <p class="o-comment-text">
                  {o.comment ?? m.commentNone()}
                </p>
                {#if saved}<p role="status">{m.commentSaved()}</p>{/if}
              {/if}
            </div>
          </section>
          {#if shown.sample}
            <section class="k-panel k-panel--flush" aria-labelledby="o-sample">
              <div class="k-panel-head"><h2 id="o-sample">{m.tabSample()}</h2></div>
              <div class="k-panel-body">
                <Lazy load={sampleView} loading={Loading}>
                  {#snippet children(SampleView)}
                    <SampleView {ws} parts={nameParts(o.full_name)} bind:runId={sampleRun} first={6} />
                  {/snippet}
                </Lazy>
              </div>
            </section>
          {/if}
        </div>
        <section class="k-panel" aria-labelledby="o-connected">
          <div class="k-panel-head"><h2 id="o-connected">{m.connected()}</h2></div>
          <!-- eslint-disable svelte/no-navigation-without-resolve -- this page's own tabs -->
          <ul class="k-rows o-rows">
            {#if schemaParts.length > 0}
              <li>
                <Icon name="layers" small />
                <a
                  href={resolve("/(app)/w/[ws]/catalog/[...path]", {
                    ws,
                    path: schemaParts.map(encodeURIComponent).join("/"),
                  })}
                >
                  {schemaParts.join(".")}
                </a>
                <span class="meta">{m.connectedSchema()}</span>
              </li>
            {/if}
            {#each sources as from (from.id)}
              <li>
                <Icon name="table" small />
                <a href={addressOf(ws, ...nameParts(from.full_name))}>{from.full_name}</a>
                <span class="meta">{m.mvReadsFrom()}</span>
              </li>
            {/each}
            {#if last}
              <li>
                <Icon name="hist" small />
                <a href={toTab("history")}>{m.connectedChange()}</a>
                <span class="meta">{@render timeAgo(last.committed_at)}</span>
              </li>
            {/if}
            <li>
              <Icon name="shield" small />
              <a href={toTab("grants")}>{m.connectedAccess()}</a>
            </li>
          </ul>
          <!-- eslint-enable svelte/no-navigation-without-resolve -->
        </section>
      </div>
    {:else if tab === "files"}
      <Lazy load={filesView} loading={Loading}>
        {#snippet children(FilesView)}
          <FilesView {ws} vol={o.id} name={o.name} fullName={o.full_name} versioned={keepsVersions(o.details)} />
        {/snippet}
      </Lazy>
    {:else if tab === "definition" && !isMetricView}
      <Lazy load={definitionView} loading={Loading}>
        {#snippet children(DefinitionView)}
          <DefinitionView {kind} details={o.details} />
        {/snippet}
      </Lazy>
    {:else if tab === "definition"}
      <Lazy load={metricView} loading={Loading}>
        {#snippet children(MetricView)}
          <MetricView {ws} details={o.details} columns={o.columns} />
        {/snippet}
      </Lazy>
    {:else if tab === "columns"}
      <Lazy load={columnsView} loading={Loading}>
        {#snippet children(ColumnsView)}
          {#key o.id}<ColumnsView columns={o.columns ?? []} />{/key}
        {/snippet}
      </Lazy>
    {:else if tab === "details"}
      <Lazy load={detailsView} loading={Loading}>
        {#snippet children(DetailsView)}
          <DetailsView object={o} {dateText} />
        {/snippet}
      </Lazy>
    {:else if tab === "history"}
      <Lazy load={historyView} loading={Loading}>
        {#snippet children(HistoryView)}
          <HistoryView {ws} id={o.id} name={o.full_name} {dateText} />
        {/snippet}
      </Lazy>
    {:else if tab === "updates"}
      <Lazy load={updatesView} loading={Loading}>
        {#snippet children(UpdatesView)}
          {#key o.id}<UpdatesView {ws} name={o.full_name} />{/key}
        {/snippet}
      </Lazy>
    {:else if tab === "health"}
      <Lazy load={healthView} loading={Loading}>
        {#snippet children(HealthView)}
          <HealthView {ws} id={o.id} {dateText} />
        {/snippet}
      </Lazy>
    {:else if tab === "branches"}
      <Lazy load={branchesView} loading={Loading}>
        {#snippet children(BranchesView)}
          <BranchesView {ws} table={{ id: o.id, name: o.full_name }} />
        {/snippet}
      </Lazy>
    {:else if tab === "lineage"}
      <Lazy load={lineageView} loading={Loading}>
        {#snippet children(LineageView)}
          {#key o.id}
            <LineageView {ws} object={o} columns={(o.columns ?? []).map((c) => c.name)} />
          {/key}
        {/snippet}
      </Lazy>
    {:else if tab === "sample"}
      <Lazy load={sampleView} loading={Loading}>
        {#snippet children(SampleView)}
          <SampleView {ws} parts={nameParts(o.full_name)} bind:runId={sampleRun} />
        {/snippet}
      </Lazy>
    {:else}
      <Lazy load={accessTab} loading={Loading}>
        {#snippet children(AccessTab)}
          <AccessTab {ws} object="{o.kind}/{o.id}" name={o.full_name} />
        {/snippet}
      </Lazy>
    {/if}
  </section>
{/if}

<style>
  /* By the room the page has, not the window: beside the tree there is less of it. */
  .o-panel {
    container-type: inline-size;
  }
  .o-cols,
  .o-main {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-4);
    align-items: start;
  }
  @container (min-width: 760px) {
    .o-cols {
      grid-template-columns: minmax(0, 1fr) 280px;
    }
  }
  @container (min-width: 1100px) {
    .o-cols {
      grid-template-columns: minmax(0, 1fr) var(--w-side);
    }
  }
  .o-end {
    margin-left: auto;
  }
  .o-rows > li {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    padding-inline: 16px;
  }
  .o-rows > li:last-child {
    border-bottom: 0;
  }
  .o-rows a {
    overflow-wrap: anywhere;
  }
  .o-comment-text {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .o-comment {
    display: grid;
    gap: var(--space-2);
    max-width: var(--w-form);
  }
  .o-actions {
    display: flex;
    gap: var(--space-2);
  }
</style>
