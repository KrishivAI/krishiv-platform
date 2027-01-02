<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The editor of a dashboard: its panels on the grid, where each is moved and resized, and the settings of the
     dashboard or of the chosen panel beside them. Nothing is sent until "Save"; a save that meets a newer version
     takes the other person's changes in and asks for one more look. -->
<script lang="ts">
  import { tick, untrack } from "svelte";
  import { beforeNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { runsSql } from "#lib/computes/only.ts";
  import { usableComputesQuery } from "#lib/computes/queries.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as panelText from "#lib/i18n/gen/dashboards-panel.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { withValues } from "./bind.ts";
  import BoardSettings from "./BoardSettings.svelte";
  import { problems, type Problem } from "./check.ts";
  import { readChoices, runBody } from "./choices.ts";
  import {
    computeOf,
    hasRows,
    readDashboard,
    type DashboardObject,
    type DashboardRun,
    type Grid,
    type Panel,
    type PanelRun,
    type Source,
    type Viz,
  } from "./document.ts";
  import { Drafts } from "./drafts.svelte.ts";
  import { savedQueriesQuery, saveDashboard } from "./edit-queries.ts";
  import * as edit from "./edit.ts";
  import type { Raw } from "./edit.ts";
  import EditTile from "./EditTile.svelte";
  import { merge } from "./merge.ts";
  import PanelSettings from "./PanelSettings.svelte";
  import { problemText } from "./problem-text.ts";
  import { draftRun, ranFor, valuesOf, type Versions } from "./ran.ts";
  import { dashboardQuery, dashboardsKey, runDashboard, runQuery, savedSince } from "./queries.ts";
  import { savedMark, savedQueryQuery } from "./saved.ts";
  import { noCompute } from "./text.ts";

  let { ws, object }: { ws: string; /** As it was when the editor opened. */ object: DashboardObject } = $props();

  const MOST_STEPS = 100;
  const keysId = $props.id();
  const client = useQueryClient();
  const first = untrack(() => object);
  const id = first.id;

  let saved = $state.raw({ doc: first.document as Raw, version: first.version });
  let doc = $state.raw<Raw>(first.document as Raw);
  let versions = $state.raw<Versions>({ [first.version]: readDashboard(first.document) });
  let past = $state.raw<readonly Raw[]>([]);
  let lastKey = "";
  let chosen = $state<string | null>(null);
  /** The panel being moved and the document before the move, so that every step starts from there. */
  let held = $state.raw<{ id: string; doc: Raw } | null>(null);
  /** The panels' order while one is moved: the page does not reorder itself under the pointer or the focus. */
  let order = $state.raw<readonly string[] | null>(null);
  let said = $state("");
  let saving = $state(false);
  let justSaved = $state(false);
  let failed = $state.raw<unknown>(null);
  let listed = $state(false);
  let clashes = $state.raw<readonly string[] | null>(null);

  const d = $derived(readDashboard(doc));
  const savedD = $derived(readDashboard(saved.doc));
  const dirty = $derived(!edit.same(doc, saved.doc));
  const title = $derived(d.title || first.name);
  const panels = $derived(order ? order.flatMap((one) => d.panels.find((p) => p.id === one) ?? []) : d.panels);
  const panel = $derived(d.panels.find((p) => p.id === chosen));
  const raw = $derived(edit.panelsOf(doc).find((p) => p.id === chosen));
  const wrong = $derived(listed ? problems(doc) : []);

  let now = $state(Date.now());
  $effect(() => {
    const timer = setInterval(() => (now = Date.now()), 60_000);
    return () => clearInterval(timer);
  });

  // ---- The rows: the saved dashboard's own run, and a run of its own for each query that is not saved yet ----
  const queries = createQuery(() => savedQueriesQuery(ws));
  const usable = createQuery(() => usableComputesQuery(ws));
  const computes = $derived(usable.data?.items.filter(runsSql) ?? []);
  const names = $derived(computes.map((c) => c.name));
  const compute = $derived(computeOf(d, names));
  /** It names the version, so that a newer one, which may have other queries and another compute, starts nothing. */
  const request = $derived({ ...runBody(readChoices(new URLSearchParams(), savedD)), version: saved.version });
  const run = createQuery(() => ({
    ...runQuery(ws, id, {
      version: saved.version,
      refresh: "off",
      enabled: savedD.panels.some(hasRows),
      request,
    }),
    placeholderData: (before) => before,
  }));
  /** The panels that were run again by themselves since the whole run: what each gave, or why it has no rows. */
  let alone = $state.raw<Readonly<Record<string, DashboardRun | { hint: string }>>>({});
  /** Those of them that are being started. */
  let starting = $state.raw<readonly string[]>([]);
  function runAll() {
    alone = {};
    void run.refetch();
  }
  const drafts = new Drafts(
    untrack(() => ws),
    async (name, of) => {
      const query = await client.fetchQuery({ ...savedQueryQuery(ws, name), staleTime: 0 });
      return {
        saved: savedMark(query),
        bound: withValues(query.document, of, readChoices(new URLSearchParams(), of), Date.now()),
      };
    },
  );

  /** Whether the saved dashboard runs this very query on this compute. */
  const inSaved = (p: Panel) =>
    d.compute === savedD.compute &&
    edit.same(p.source, savedD.panels.find((one) => one.id === p.id && hasRows(one))?.source);
  /** Whether it also gives the query the values that are set here. */
  const sameValues = $derived(valuesOf(d) === valuesOf(savedD));
  /** Somebody saved since: with nothing changed here theirs is taken at once, otherwise at the save. */
  const newer = $derived(savedSince(run.error));
  $effect(() => {
    if (newer && !dirty && !saving) untrack(() => void takeTheirs());
  });
  const draftOf = (p: Panel) => (compute ? drafts.of(p.source, compute, d) : undefined);
  const named = (p: Panel) =>
    p.source.type === "saved_query" ? p.source.name !== "" : p.source.type === "sql" && p.source.sql.trim() !== "";

  type Preview = { run?: PanelRun; hint?: string };
  function preview(p: Panel): Preview {
    if (!hasRows(p)) return {};
    if (!named(p)) return { hint: e.hintChoose() };
    const draft = draftOf(p);
    // A panel the saved dashboard runs shows that run; a draft run from before the save only until it comes. With
    // another period or default it shows it until it is run with that.
    if (inSaved(p) && (sameValues || !draft)) {
      const own = alone[p.id];
      if (own && "hint" in own) return own;
      const part = ranFor(own, versions, savedD, p) ?? ranFor(run.data, versions, savedD, p);
      if (part) return { run: part };
      if (starting.includes(p.id)) return {};
      if (draft?.state !== "ran") {
        if (newer) return { hint: e.hintNewer() };
        if (run.isError)
          return {
            hint: noCompute(run.error) ? e.hintNoCompute() : e.hintFailed(),
          };
        return {};
      }
    }
    if (!compute) return usable.isPending ? {} : { hint: e.hintNoCompute() };
    if (!draft) return { hint: e.hintRun() };
    if (draft.state === "parameters") return { hint: e.hintSave() };
    return { run: draftRun(p.id, draft) };
  }
  function again(p: Panel) {
    if (inSaved(p) && sameValues) void runOne(p.id);
    else if (compute) void drafts.start(p.source, compute, d);
  }
  /** Runs one panel of the saved dashboard at the version read here: no other query, and no compute of a newer one. */
  async function runOne(which: string) {
    if (starting.includes(which)) return;
    const { version } = saved;
    const { [which]: before, ...others } = alone;
    if (before && "hint" in before) alone = others;
    starting = [...starting, which];
    const give = (own: DashboardRun | { hint: string }) => {
      // A save meanwhile runs all of them.
      if (saved.version === version) alone = { ...alone, [which]: own };
    };
    try {
      give(await runDashboard(ws, id, { ...request, panels: [which] }));
    } catch (error) {
      if (savedSince(error)) {
        give({ hint: e.hintNewer() });
        if (!dirty) await takeTheirs();
      } else if (noCompute(error)) give({ hint: e.hintNoCompute() });
      else {
        const error_class = error instanceof ApiError ? error.code : "ERROR";
        const error_message = error instanceof Error ? error.message : String(error);
        give({ version, panels: [{ panel: which, error_class, error_message }] });
      }
    } finally {
      starting = starting.filter((one) => one !== which);
    }
  }

  // ---- Changes ----
  const focus = (field: string) => tick().then(() => document.getElementById(field)?.focus());

  function step(before: Raw, key = "") {
    if (key === "" || key !== lastKey) past = [...past.slice(1 - MOST_STEPS), before];
    lastKey = key;
    justSaved = false;
  }
  function change(next: Raw, key = "") {
    settle();
    if (edit.same(next, doc)) return;
    step(doc, key);
    doc = next;
  }
  function undo() {
    if (held) {
      putBack();
      return;
    }
    const before = past.at(-1);
    if (!before) return;
    past = past.slice(0, -1);
    lastKey = "";
    justSaved = false;
    doc = before;
  }

  function move(which: string, grid: Grid) {
    if (held && held.id !== which) settle();
    const from = held ?? { id: which, doc };
    const to = edit.clamp(grid);
    const next = edit.place(from.doc, which, to);
    const before = readDashboard(from.doc).panels.find((p) => p.id === which)?.grid;
    if (next === from.doc && !edit.same(to, before)) return;
    order ??= d.panels.map((p) => p.id);
    held = from;
    doc = next;
    const p = d.panels.find((one) => one.id === which);
    if (p) {
      const { x, y, w, h } = p.grid;
      said = e.placedAt({ title: p.title || panelText.untitled(), x: x + 1, y: y + 1, w, h });
    }
  }
  function settle() {
    if (!held) return;
    const handle = `handle-${held.id}`;
    const before = held.doc;
    held = null;
    if (!edit.same(before, doc)) step(before);
    // The page goes back to its reading order, and the moved handle keeps the focus.
    const focused = document.activeElement?.id === handle;
    order = null;
    if (focused) void focus(handle);
  }
  function putBack() {
    if (!held) return;
    doc = held.doc;
    held = null;
    order = null;
  }

  function choose(which: string | null) {
    settle();
    chosen = which;
  }
  function add(viz: Viz, source: Source) {
    settle();
    const made = edit.addPanel(doc, { title: "", source, viz });
    change(made.doc);
    chosen = made.id;
    void focus("panel-title");
  }
  function back() {
    const was = chosen;
    choose(null);
    if (was) void focus(`handle-${was}`);
  }
  function remove(which: string) {
    change(edit.removePanel(doc, which));
    chosen = null;
    void focus("add-panel");
  }
  function press(event: PointerEvent) {
    const on = event.target as Element;
    if (on.closest("a, button, .db-corner")) return;
    const which = on.closest(".db-panel")?.getAttribute("aria-labelledby")?.slice("panel-".length);
    if (which && which !== chosen) choose(which);
  }

  // ---- Saving ----
  function goTo(p: Problem) {
    choose(p.panel ?? null);
    void focus(
      p.panel !== undefined ? "panel-title" : p.variable !== undefined ? `filter-${p.variable}` : "board-title",
    );
  }

  function keep(next: DashboardObject) {
    saved = { doc: next.document as Raw, version: next.version };
    alone = {};
    versions = { ...versions, [next.version]: readDashboard(next.document) };
    client.setQueryData(dashboardQuery(ws, id).queryKey, next);
  }
  async function save() {
    settle();
    failed = null;
    clashes = null;
    listed = problems(doc).length > 0;
    if (listed || saving) return;
    saving = true;
    const sent = doc;
    try {
      const next = await saveDashboard(ws, id, saved.version, sent);
      keep(next);
      if (doc === sent) {
        doc = next.document as Raw;
        justSaved = true;
      }
      lastKey = "";
      void client.invalidateQueries({ queryKey: dashboardsKey(ws), predicate: (q) => q.queryKey[3] !== id });
    } catch (error) {
      if (error instanceof ApiError && error.status === 412) await takeIn();
      else failed = error;
    } finally {
      saving = false;
    }
  }
  /** Somebody saved meanwhile: their version with the changes made here on top, to be looked at and saved again. */
  async function takeIn() {
    try {
      const theirs = await client.fetchQuery({ ...dashboardQuery(ws, id), staleTime: 0 });
      settle();
      const both = merge(saved.doc, doc, theirs.document as Raw);
      step(doc);
      doc = edit.settled(both.doc);
      clashes = both.clashes.map((c) => c.name);
      keep(theirs);
    } catch (error) {
      failed = error;
    }
  }
  /** Their version in place of one that nothing was changed in. When it cannot be read, each panel says why it is empty. */
  async function takeTheirs() {
    const theirs = await client.fetchQuery({ ...dashboardQuery(ws, id), staleTime: 0 }).catch(() => undefined);
    if (!theirs || theirs.version <= saved.version || dirty || saving || held) return;
    keep(theirs);
    doc = theirs.document as Raw;
    past = [];
    lastKey = "";
  }
  const denied = $derived(failed instanceof ApiError && failed.status === 403);

  // ---- Leaving ----
  let asking = $state(false);
  let target: URL | null = null;
  let passing = false;
  beforeNavigate(({ willUnload, cancel, to }) => {
    // After a sign-out the browser must not ask either: the page would stay for whoever is next.
    if (passing || !dirty || leavesSession(to)) return;
    cancel();
    if (willUnload || !to) return;
    target = to.url;
    asking = true;
  });
  function leave() {
    asking = false;
    if (!target) return;
    passing = true;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started, let through
    void goto(target);
  }
</script>

<div class="k-page-head">
  <div>
    <nav class="k-crumbs" aria-label={e.crumbs()}>
      <a href={resolve("/(app)/w/[ws]/dashboards", { ws })}>{m.title()}</a>
      <a href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: id })}>{savedD.title || first.name}</a>
      <span>{m.change()}</span>
    </nav>
    <h1>{e.editTitle({ title })}</h1>
    <p class="sub" role="status">{dirty ? e.unsaved() : justSaved ? e.savedNow() : ""}</p>
  </div>
  <div class="actions">
    <button type="button" class="k-btn" disabled={past.length === 0 && !held} onclick={undo}>{e.undo()}</button>
    <a class="k-btn" href={resolve("/(app)/w/[ws]/dashboards/[dashboard]", { ws, dashboard: id })}>{e.done()}</a>
    <button type="button" class="k-btn k-btn--primary" disabled={!dirty || saving} onclick={save}>
      {saving ? e.saving() : e.save()}
    </button>
  </div>
</div>

{#if denied}
  <div class="k-callout k-callout--warn stack" role="alert"><b>{e.deniedTitle()}</b><span>{e.denied()}</span></div>
{:else if failed}
  <ErrorState error={failed} title={e.saveFailed()} onRetry={save} />
{/if}
{#if clashes}
  <div class="k-callout k-callout--warn stack" role="alert">
    <b>{e.clashTitle()}</b>
    <span>{clashes.length ? e.clashBody({ names: clashes.join(", ") }) : e.clashNone()}</span>
  </div>
{/if}
{#if wrong.length}
  <div class="k-callout k-callout--warn stack" role="alert">
    <b>{e.problemsTitle()}</b>
    <ul class="de-problems">
      {#each wrong as p, i (i)}
        <li><button type="button" class="de-link" onclick={() => goTo(p)}>{problemText(p, d)}</button></li>
      {/each}
    </ul>
  </div>
{/if}
{#if run.isError && !newer && !noCompute(run.error)}
  <ErrorState error={run.error} onRetry={runAll} />
{/if}

<span class="sr-only" id={keysId}>{e.keys()}</span>
<span class="sr-only" aria-live="polite">{said}</span>
<div class="de-layout">
  <div class="de-board">
    {#if panels.length === 0}
      <Empty title={e.noPanelsTitle()} body={e.noPanelsBody()} icon="dash" />
    {:else}
      <div class="db-grid db-grid--edit" role="presentation" onpointerdown={press}>
        {#each panels as p (p.id)}
          {@const shown = preview(p)}
          <EditTile
            {ws}
            panel={p}
            run={shown.run}
            hint={shown.hint}
            renewing={(run.isFetching && run.data !== undefined && inSaved(p)) || starting.includes(p.id)}
            {now}
            chosen={p.id === chosen}
            {keysId}
            retry={() => again(p)}
            choose={() => choose(p.id)}
            move={(to) => move(p.id, to)}
            {settle}
            {putBack}
          />
        {/each}
      </div>
    {/if}
  </div>
  <aside class="de-side" aria-label={panel ? e.panelSettings() : e.settings()}>
    {#if panel && raw}
      {#key panel.id}
        <PanelSettings
          {ws}
          {panel}
          {raw}
          run={preview(panel).run}
          running={(inSaved(panel) && sameValues && run.isFetching) ||
            starting.includes(panel.id) ||
            draftOf(panel)?.state === "starting"}
          queries={queries.data}
          queriesError={queries.error}
          patch={(p, key) => change(edit.patchPanel(doc, panel.id, p), key)}
          fill={(viz) => (doc = edit.patchPanel(doc, panel.id, { viz }))}
          place={(grid) => {
            move(panel.id, grid);
            settle();
          }}
          start={compute ? () => again(panel) : undefined}
          remove={() => remove(panel.id)}
          {back}
        />
      {/key}
    {:else}
      <BoardSettings
        {doc}
        {d}
        computes={computes.map((c) => c.name)}
        queries={queries.data}
        {change}
        addPanel={() => add({ type: "table" }, { type: "saved_query", name: "" })}
        addText={() => add({ type: "text", markdown: "" }, { type: "none" })}
      />
    {/if}
  </aside>
</div>

<Confirm
  bind:open={asking}
  title={e.leaveTitle()}
  action={e.leaveAction()}
  dismiss={e.leaveStay()}
  danger
  onconfirm={leave}
>
  <p>{e.leaveBody()}</p>
</Confirm>
