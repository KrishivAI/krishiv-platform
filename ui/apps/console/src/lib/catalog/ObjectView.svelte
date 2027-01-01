<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- An object's page under its head, each tab filled only by what the API answers and in a chunk of its own; the tab is
     kept in the address (`?tab=`). A table or a view opens on its columns, under one line that the head shows (`lead`)
     and its comment; what is rarely needed (Details, Health, Branches) is a tab only while it is open, and the head's
     menu leads there (`more`) and asks for the rest (`ask`). Every other kind has its facts, then Overview with the
     comment and what the object is connected to. The comment is changed on the version shown (If-Match; a 412 is
     "Changed since you opened it"). -->
<script lang="ts">
  import { onDestroy, tick, untrack } from "svelte";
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
    type ObjectItem,
    SAMPLED,
    setComment,
    UPDATED,
  } from "./objects.ts";
  import { isDefined } from "./definition.ts";
  import { metricDefinition } from "./metricview.ts";
  import { LINEAGE_SERVED } from "./served.ts";
  import type { DropAnswer } from "#lib/lineage/lineage.ts";
  import { objectQuery, ownerQuery, ownerText, stateQuery } from "./queries.ts";
  import { rowCount, statsQuery } from "./tablestats.ts";

  let {
    ws,
    id,
    lead = $bindable(),
    more = $bindable([]),
    ask,
    ondropped,
    onclosed,
  }: {
    ws: string;
    id: string;
    /** A table's or view's one line for the head: undefined until it is known, "" when there is nothing to say. */
    lead?: string | undefined;
    /** The views the head's menu leads to. */
    more?: { label: string; href: string }[];
    /** What the head's menu asked for; a new object each time. */
    ask?: { what: "comment" | "rename" | "drop" } | undefined;
    ondropped?: () => void;
    /** The comment's form, asked for from the head, was closed. */
    onclosed?: () => void;
  } = $props();

  const client = useQueryClient();
  // What the drop answered. The object itself is gone, so its page is not read again.
  let dropped = $state.raw<DropAnswer>();
  const object = createQuery(() => ({ ...objectQuery(ws, id), enabled: dropped === undefined, retry: false }));
  const o = $derived(object.data);
  const owner = createQuery(() => ownerQuery(ws, o));
  const isMetricView = $derived(o?.kind === "metric_view");
  const isTable = $derived(o?.kind === "table");
  const plain = $derived(SAMPLED.includes(o?.kind ?? ""));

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
  /** A table's or a view's tabs in their order; the last three are shown while they are open. */
  const PLAIN: readonly Tab[] = [
    "columns",
    "sample",
    "updates",
    "definition",
    "history",
    "lineage",
    "grants",
    "health",
    "branches",
    "details",
  ];
  const RARE: readonly Tab[] = ["health", "branches", "details"];
  // What a pipeline fills is a table of the catalog like any other: only the state's answer tells them apart.
  const filled = createQuery(() => ({ ...stateQuery(ws, o?.full_name ?? ""), enabled: isTable, retry: false }));
  const isFilled = $derived(
    isTable &&
      (filled.isPending
        ? page.url.searchParams.get("tab") === "updates"
        : !(filled.error instanceof ApiError && filled.error.status === 404)),
  );
  // A volume opens on its files: they are what it is for.
  const shown = $derived<Record<Tab, boolean>>({
    files: kind === "volume",
    overview: true,
    updates: UPDATED.includes(kind) || isFilled,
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
  const ids = $derived((plain ? PLAIN : (Object.keys(LABELS) as Tab[])).filter((id) => shown[id]) as [Tab, ...Tab[]]);
  const tab = $derived(openTab(page.url, ids));
  const tabs = $derived(
    ids
      .filter((id) => !plain || id === tab || !RARE.includes(id))
      .map((id) => ({
        id,
        label: LABELS[id](),
        ...(!plain && id === "columns" && { count: o?.columns?.length ?? 0 }),
      })),
  );
  const toTab = (id: Tab) => tabHref(page.url, id, ids[0], ["prefix"]);
  let sampleRun = $state<string>();

  const when = $derived(
    new Intl.DateTimeFormat(locale(), {
      timeZone: timeZone(),
      dateStyle: "medium",
      timeStyle: "short",
      hourCycle: "h23",
    }),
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
  // When the question itself fails, reading says what is wrong.
  const allowed = $derived(reads.isPending ? undefined : reads.data !== false);
  const facts = $derived(
    o
      ? [
          ...measured,
          // A table's or a view's is in the line under its name, and in full below these.
          ...(plain ? [] : [{ label: m.factUpdated(), value: updatedAgo }]),
          { label: m.factOwner(), value: ownerText(owner, o.owner) },
          ...(reads.isSuccess ? [{ label: m.factYouCan(), value: reads.data ? m.canRead() : m.canSee() }] : []),
        ]
      : [],
  );
  // The head's line: how many rows, when they last changed.
  const leadText = $derived.by(() => {
    if (dropped || object.isError) return "";
    if (!o) return undefined;
    if (!plain) return "";
    if (isTable && stats.isPending) return undefined;
    const count = last && rowCount(last);
    const rows = count && "rows" in count ? count.rows : undefined;
    const at = Date.parse(updated);
    const day = new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium" });
    const time = new Intl.DateTimeFormat(locale(), {
      timeZone: timeZone(),
      hour: "2-digit",
      minute: "2-digit",
      hourCycle: "h23",
    });
    return [
      rows === undefined ? "" : rows === 1 ? m.leadRow() : m.leadRows({ n: compact(rows) }),
      Number.isFinite(at) ? m.leadUpdated({ when: (day.format(at) === day.format(now) ? time : day).format(at) }) : "",
    ]
      .filter(Boolean)
      .join(" ");
  });
  const compact = (n: number) =>
    new Intl.NumberFormat(
      locale(),
      n < 1_000_000 ? {} : { notation: "compact", compactDisplay: "long", maximumFractionDigits: 1 },
    ).format(n);
  $effect(() => {
    lead = leadText;
  });
  $effect(() => {
    more =
      plain && !dropped ? RARE.filter((id) => shown[id]).map((id) => ({ label: LABELS[id](), href: toTab(id) })) : [];
  });
  const schemaParts = $derived(nameParts(o?.full_name ?? "").slice(0, -1));

  // The comment, changed on the version it was read at when the edit began: the object may be read again meanwhile.
  let editVersion = 0;
  let editing = $state(false);
  let draft = $state("");
  let saving = $state(false);
  let commentError = $state<unknown>();
  let saved = $state(false);
  function startEdit() {
    // Asked for again while it is open: what was typed stays.
    if (!o || editing) return;
    draft = o.comment ?? "";
    editVersion = o.version;
    commentError = undefined;
    saved = false;
    editing = true;
  }
  function closeEdit() {
    editing = false;
    if (plain) onclosed?.();
  }
  $effect(() => {
    if (ask?.what !== "comment") return;
    untrack(startEdit);
    void tick().then(() => document.getElementById("o-comment")?.focus());
  });
  // Rename and Drop are loaded when first asked for, and stay for their answer.
  let changing = $state.raw<{ what: "rename" | "drop" }>();
  $effect(() => {
    const what = ask?.what;
    if (what === "rename" || what === "drop") changing = { what };
  });
  async function save() {
    if (!o) return;
    saving = true;
    commentError = undefined;
    try {
      const next = await setComment(ws, o.id, editVersion, draft.trim() === "" ? null : draft);
      client.setQueryData(keys.object(ws, o.id), next);
      saved = true;
      closeEdit();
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

{#snippet commentForm()}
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
      <button class="k-btn k-btn--ghost" type="button" onclick={closeEdit}>
        {s.cancel()}
      </button>
    </div>
  </form>
  {#if commentError}
    <ErrorState error={commentError} onRetry={changed ? reload : save} />
  {/if}
{/snippet}
{#snippet certification(o: ObjectItem)}
  {#if CERTIFIABLE.includes(o.kind)}
    {@const object = `${o.kind}/${o.id}`}
    <Lazy load={certificationNote}>
      {#snippet children(CertificationNote)}<CertificationNote {ws} {object} {dateText} />{/snippet}
    </Lazy>
  {/if}
{/snippet}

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
  {#if plain}
    {#if editing}
      <div class="o-about">{@render commentForm()}</div>
    {:else if o.comment}
      <p class="o-comment-text o-about">{o.comment}</p>
    {/if}
    <p class="sr-only" role="status">{saved ? m.commentSaved() : ""}</p>
    {@render certification(o)}
    {#if changing}
      <Lazy load={objectActions}>
        {#snippet children(ObjectActions)}
          <ObjectActions {ws} {o} ask={changing} ondropped={(answer) => gone(answer, o.schema_id)} />
        {/snippet}
      </Lazy>
    {/if}
  {:else}
    <div aria-busy={owner.isLoading}><Facts items={facts} /></div>
  {/if}
  {#if hasLineage && !plain}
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
          {@render certification(o)}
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
                {@render commentForm()}
              {:else}
                <p class="o-comment-text">
                  {o.comment ?? m.commentNone()}
                </p>
                {#if saved}<p role="status">{m.commentSaved()}</p>{/if}
              {/if}
            </div>
          </section>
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
      {#if plain}<div aria-busy={owner.isLoading}><Facts items={facts} /></div>{/if}
      <Lazy load={detailsView} loading={Loading}>
        {#snippet children(DetailsView)}
          <DetailsView object={o} measured={plain && last?.total_bytes != null} {dateText} />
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
          <SampleView {ws} parts={nameParts(o.full_name)} bind:runId={sampleRun} {allowed} />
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
  .o-about {
    max-width: 80ch;
    margin-bottom: var(--space-4);
    color: var(--text-2);
  }
  .o-comment-text {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .o-comment-text.o-about {
    margin-bottom: var(--space-4);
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
