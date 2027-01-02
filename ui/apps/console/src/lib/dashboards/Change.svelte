<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A dashboard being arranged: panels are dragged or moved one place, made wider at their right edge, removed and
     added. Nothing is sent until Done, which saves one version; a save that meets a newer one takes the other
     person's changes in and asks for one more look. Filters, SQL and the compute are on the page behind the link. -->
<script lang="ts">
  import { tick, untrack } from "svelte";
  import { beforeNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { MediaQuery } from "svelte/reactivity";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { usableComputesQuery } from "#lib/computes/queries.ts";
  import * as e from "#lib/i18n/gen/dashboards-edit.ts";
  import * as m from "#lib/i18n/gen/dashboards.ts";
  import * as panelText from "#lib/i18n/gen/dashboards-panel.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";
  import { isNumeric } from "#lib/sql/cells.ts";
  import { isTerminal } from "#lib/sql/statement.ts";
  import { complete, needsPeriod, ownPeriod, refusesPeriod, withValues } from "./bind.ts";
  import { problems } from "./check.ts";
  import type { Choices } from "./choices.ts";
  import {
    computeOf,
    GRID_COLUMNS,
    hasRows,
    readDashboard,
    type Dashboard,
    type DashboardObject,
    type DashboardRun,
    type Panel,
    type PanelRun,
    type Source,
    type Viz,
  } from "./document.ts";
  import { Drafts } from "./drafts.svelte.ts";
  import { saveDashboard } from "./edit-queries.ts";
  import { MAX_PANELS, panelsOf, same, type Raw } from "./edit.ts";
  import * as flow from "./flow.ts";
  import { merge } from "./merge.ts";
  import NewChart from "./NewChart.svelte";
  import NewText from "./NewText.svelte";
  import { problemText } from "./problem-text.ts";
  import { draftRun, ranFor, valuesOf, type Versions } from "./ran.ts";
  import { dashboardQuery, panelRowsQuery, panelStatementQuery } from "./queries.ts";
  import { columnIndex, MOST } from "./rows.ts";
  import { savedMark, savedQueryQuery } from "./saved.ts";
  import { noCompute } from "./text.ts";
  import Tile from "./Tile.svelte";
  import { Tried } from "./tried.ts";

  let {
    ws,
    object,
    choices,
    run,
    error,
    now,
    retry,
    back,
    onSaved,
  }: {
    ws: string;
    /** As it is stored; the change begins with the first one. */
    object: DashboardObject;
    /** The period and the variables the page shows. */
    choices: Choices;
    /** The last run of the saved dashboard, whichever version that was. */
    run: DashboardRun | undefined;
    /** Why they could not be run. */
    error: unknown;
    now: number;
    retry: () => void;
    /** The page to come back to. */
    back: string;
    onSaved: () => Promise<void>;
  } = $props();

  const client = useQueryClient();
  const uid = $props.id();
  const first = untrack(() => object);
  const id = first.id;
  let saved = $state.raw({ doc: first.document as Raw, version: first.version });
  let doc = $state.raw<Raw>(first.document as Raw);
  let versions = $state.raw<Versions>({ [first.version]: readDashboard(first.document) });
  let adding = $state<"chart" | "text" | null>(null);
  let said = $state("");
  let saving = $state(false);
  let failed = $state.raw<unknown>(null);
  let clashes = $state.raw<readonly string[] | null>(null);
  /** The charts and filters whose own times the period of the other side's changes replaces. */
  let retimed = $state.raw<readonly string[]>([]);
  let checked = $state(false);
  /** The new charts, by name, that cannot be saved with their query as it is now, and why. */
  let lacking = $state.raw<readonly { title: string; problem: string }[]>([]);
  /** The run whose rows each new chart's columns were chosen from or found in, by panel; `ranAs` names it. */
  let fits: Readonly<Record<string, string>> = {};
  /** Why a removed panel could not come back. */
  let full = $state("");
  /** The stored charts and filters, by id, that the person was told show other rows with a period that is new. */
  let told: readonly string[] = [];

  const d = $derived(readDashboard(doc));
  const lines = $derived(flow.linesOf(d.panels));
  const savedD = $derived(readDashboard(saved.doc));
  const dirty = $derived(!same(doc, saved.doc));
  const title = $derived(d.title || first.name);
  const wrong = $derived(checked ? problems(doc) : []);
  const denied = $derived(failed instanceof ApiError && failed.status === 403);
  const nameOf = (p: Panel) => p.title || panelText.untitled();
  /** Removed here and still stored: each can come back. */
  const removed = $derived(savedD.panels.filter((p) => !d.panels.some((one) => one.id === p.id)));

  // ---- The rows of a panel that is not saved yet ----
  const usable = createQuery(() => usableComputesQuery(ws));
  const compute = $derived(computeOf(d, usable.data?.items.map((c) => c.name) ?? []));
  /** The period a dashboard starts with, once a chart that reads one is added to it. */
  const FIRST_PERIOD = "last_7d";
  /** The dashboard's period once it has a panel of this query: the preview runs with what is then saved. */
  const periodWith = (document: unknown, of: Dashboard) =>
    of.time_range ?? (needsPeriod(document, of) ? FIRST_PERIOD : null);
  /** A saved query as it is now, with the values it gets here. */
  async function readQuery(name: string, of: Dashboard) {
    const query = await client.fetchQuery({ ...savedQueryQuery(ws, name), staleTime: 0 });
    const { document } = query;
    const bound = withValues(document, { ...of, time_range: periodWith(document, of) }, choices, Date.now());
    return { saved: savedMark(query), bound };
  }
  const drafts = new Drafts(
    untrack(() => ws),
    readQuery,
    // A chart keeps the rows of its preview when adding it gives the dashboard its first period. What is chosen counts:
    // a choice that a newer version does not offer any more is gone.
    (of) => JSON.stringify([valuesOf({ ...of, time_range: of.time_range ?? FIRST_PERIOD }), choices]),
  );
  const draftOf = (source: Source) => (compute ? drafts.of(source, compute, d) : undefined);
  const start = (source: Source) => {
    if (compute) void drafts.start(source, compute, d);
  };
  /** One run of a saved query: its state (`mark`), and the compute and the values it got. */
  const ranAs = (source: Source, mark: string) =>
    compute ? JSON.stringify([drafts.keyOf(source, compute, d), mark]) : undefined;
  /** The query chosen before the computes were known. */
  let waiting = $state.raw<Source | null>(null);
  $effect(() => {
    if (!compute || !waiting) return;
    const source = waiting;
    waiting = null;
    untrack(() => start(source));
  });
  const stored = (p: Panel) => savedD.panels.some((one) => one.id === p.id && same(one.source, p.source));
  // What was run here and is not saved runs again when a newer version gives it another compute or other values.
  $effect(() => {
    if (!compute) return;
    for (const p of d.panels) {
      if (!drafts.asked(p.source) || draftOf(p.source)) continue;
      if (stored(p)) continue;
      untrack(() => start(p.source));
    }
  });
  function runOf(p: Panel): PanelRun | undefined {
    const part = ranFor(run, versions, savedD, p);
    if (part) return part;
    return draftRun(p.id, draftOf(p.source));
  }
  /** What a panel says in place of its rows when none can come. */
  function hintOf(p: Panel): string | undefined {
    if (!hasRows(p) || runOf(p)) return undefined;
    if (newer && savedD.panels.some((one) => one.id === p.id)) return e.hintNewer();
    if (!compute && !usable.isPending) return e.hintNoCompute();
    const draft = draftOf(p.source);
    if (draft?.state === "parameters") return e.needValue();
    if (!error || draft) return undefined;
    return noCompute(error) ? e.hintNoCompute() : e.hintFailed();
  }

  /** Somebody saved since: with nothing changed here theirs is taken at once, otherwise at Done. */
  const newer = $derived(object.version > saved.version);
  $effect(() => {
    if (!newer || dirty || saving) return;
    untrack(() => {
      keep(object);
      change(object.document as Raw);
    });
  });

  // ---- Arranging ----
  const wide = new MediaQuery("(min-width: 1100px)");
  const focus = (field: string) => tick().then(() => document.getElementById(field)?.focus());
  const buttonId = (what: string, panel: string) => `${uid}-${what}-${panel}`;

  function change(next: Raw) {
    doc = next;
    checked = false;
    lacking = [];
    full = "";
  }
  /** Why no panel can be added, in words. */
  const noRoom = () => problemText({ what: d.panels.length >= MAX_PANELS ? "panels" : "place" }, d);
  function move(p: Panel, by: -1 | 1) {
    const to = d.panels.indexOf(p) + by;
    change(flow.moveTo(doc, p.id, to));
    said = e.placeSaid({ title: nameOf(p), n: to + 1, of: d.panels.length });
    // The pressed button keeps the focus; at the end of the order it cannot be pressed again, so its other does.
    const end = by < 0 ? to === 0 : to === d.panels.length - 1;
    void focus(buttonId(by < 0 !== end ? "up" : "down", p.id));
  }
  /** The queries whose charts gave the dashboard its first period. */
  let wantPeriod: readonly Source[] = [];
  /** The period goes with the last chart that brought it. */
  function withoutPeriod(next: Raw, gone: Panel): Raw {
    const wants = (p: Panel) => wantPeriod.some((source) => same(source, p.source));
    if (savedD.time_range !== null || !wants(gone) || readDashboard(next).panels.some(wants)) return next;
    return { ...next, time_range: saved.doc.time_range };
  }
  function remove(p: Panel) {
    const at = d.panels.indexOf(p);
    change(withoutPeriod(flow.without(doc, p.id), p));
    const next = d.panels[at] ?? d.panels[at - 1];
    void focus(next ? buttonId("remove", next.id) : `${uid}-new`);
  }
  async function shown(panel: string) {
    await tick();
    document.getElementById(`panel-${panel}`)?.closest(".db-panel")?.scrollIntoView({ block: "nearest" });
  }
  type OwnTimes = { id: string; name: string; breaks: boolean };
  /**
   * The charts and filters, by name, whose query has times of its own: a first period would take their place and change
   * their rows. One whose query cannot be read may be such a one: others may read it, and the server answers this
   * person as if it were gone. `breaks`: it would not run at all with a period.
   */
  async function ownTimes(
    panels: readonly Panel[],
    variables: Dashboard["variables"] = [],
    of: Dashboard = d,
  ): Promise<OwnTimes[]> {
    const reads = [
      ...panels.flatMap((p) =>
        p.source.type === "saved_query" ? [{ id: p.id, name: nameOf(p), query: p.source.name }] : [],
      ),
      ...variables.flatMap((v) =>
        v.kind.type === "query" ? [{ id: `v.${v.name}`, name: v.label, query: v.kind.saved_query }] : [],
      ),
    ];
    const found = await Promise.all(
      reads.map(async ({ id, name, query }) => {
        try {
          // As it is now: somebody may have given it times of its own since it was read here.
          const { document } = await client.fetchQuery({ ...savedQueryQuery(ws, query), staleTime: 0 });
          return ownPeriod(document, of) ? [{ id, name, breaks: refusesPeriod(document, of) }] : [];
        } catch {
          return [{ id, name, breaks: false }];
        }
      }),
    );
    return found.flat();
  }
  const broken = (found: readonly OwnTimes[]) =>
    found.filter((one) => one.breaks).map(({ name }) => ({ title: name, problem: e.problemNoPeriod() }));
  const namesOf = (found: readonly { name: string }[]) => found.map((one) => one.name).join(", ");
  /**
   * Adds it and closes its window, or says why it cannot. `document`: the saved query the panel reads. `still`: whether
   * the window that asks is still open once the other charts' queries are read.
   */
  async function add(
    panel: { title: string; source: Source; viz: Viz },
    document?: unknown,
    still: () => boolean = () => true,
  ): Promise<string> {
    if (d.time_range === null && needsPeriod(document, d)) {
      const own = await ownTimes(d.panels, d.variables);
      if (!still()) return "";
      if (own.length > 0) return e.periodChanges({ names: namesOf(own) });
    }
    const made = flow.appendNew(
      doc,
      panel,
      panelsOf(saved.doc).map((p) => p.id),
    );
    if (!made) return noRoom();
    adding = null;
    const draft = draftOf(panel.source);
    const ran = draft?.state === "ran" && draft.saved !== undefined ? ranAs(panel.source, draft.saved) : undefined;
    if (ran !== undefined) fits = { ...fits, [made.id]: ran };
    const period = periodWith(document, d);
    if (savedD.time_range === null && needsPeriod(document, d)) wantPeriod = [...wantPeriod, panel.source];
    change(period === d.time_range ? made.doc : { ...made.doc, time_range: period });
    void shown(made.id);
    return "";
  }
  async function putBack(p: Panel) {
    // Its own times were in use before a new chart brought the period.
    if (savedD.time_range === null && d.time_range !== null) {
      const own = await ownTimes([p]);
      // Pressed twice, or saved, while its query was read.
      if (saving || !removed.some((one) => one.id === p.id)) return;
      if (own.length > 0 && d.time_range !== null) {
        full = e.periodChanges({ names: namesOf(own) });
        return;
      }
    }
    const raw = panelsOf(saved.doc).find((one) => one.id === p.id);
    const next = raw && flow.append(doc, raw);
    if (!next) {
      full = noRoom();
      return;
    }
    change(next);
    void shown(p.id);
    void focus(`${uid}-new`);
  }

  let grid = $state<HTMLElement>();
  /** `x` and `width`: the pointer's place and the panel's width when it was taken. */
  let held = $state.raw<{ id: string; what: "move" | "width"; x: number; width: number } | null>(null);
  const panelAt = (element: Element | null | undefined) =>
    element?.closest(".db-panel")?.getAttribute("aria-labelledby")?.slice("panel-".length);

  function grab(event: PointerEvent) {
    const on = event.target as Element;
    if (!wide.current || event.button !== 0 || on.closest("button")) return;
    const what = on.closest(".db-width") ? "width" : on.closest(".db-panel-head") ? "move" : null;
    const which = panelAt(on);
    if (!what || !which) return;
    event.preventDefault();
    if (what === "width") (on.closest(".db-width") as HTMLElement).focus();
    // The grid holds the pointer: the panel under it moves in the page, and would lose it.
    grid?.setPointerCapture(event.pointerId);
    const { width = 0 } = on.closest(".db-panel")?.getBoundingClientRect() ?? {};
    held = { id: which, what, x: event.clientX, width };
  }
  function pull(event: PointerEvent) {
    if (!held || !grid) return;
    const own = document.getElementById(`panel-${held.id}`)?.closest(".db-panel");
    if (!own) return;
    if (held.what === "width") {
      const gap = parseFloat(getComputedStyle(grid).columnGap) || 0;
      const column = (grid.clientWidth + gap) / GRID_COLUMNS;
      // Not from where its left edge is now: that jumps when the panel goes to the next row.
      doc = flow.setWidth(doc, held.id, (held.width + event.clientX - held.x + gap) / column);
      return;
    }
    const over = document
      .elementsFromPoint(event.clientX, event.clientY)
      .map((one) => one.closest(".db-panel"))
      .find((one) => one && one !== own && grid?.contains(one));
    const from = d.panels.findIndex((p) => p.id === held?.id);
    const at = d.panels.findIndex((p) => p.id === panelAt(over));
    if (!over || at < 0) return;
    const box = over.getBoundingClientRect();
    // Beside each other the pointer's place from the left decides, under each other its place from the top.
    const beside = box.width < grid.clientWidth * 0.8;
    const past = beside ? event.clientX > box.left + box.width / 2 : event.clientY > box.top + box.height / 2;
    const to = flow.dropAt(from, at, past);
    if (to !== from) change(flow.moveTo(doc, held.id, to));
  }
  function widthKey(event: KeyboardEvent, p: Panel) {
    const by = { ArrowLeft: -1, ArrowRight: 1 }[event.key];
    if (!by) return;
    event.preventDefault();
    change(flow.setWidth(doc, p.id, p.grid.w + by));
  }

  function reset() {
    change(saved.doc);
    failed = null;
    clashes = null;
    retimed = [];
    told = [];
  }

  // ---- Saving ----
  function keep(next: DashboardObject) {
    saved = { doc: next.document as Raw, version: next.version };
    versions = { ...versions, [next.version]: readDashboard(next.document) };
    client.setQueryData(dashboardQuery(ws, id).queryKey, next);
  }
  /** Why a chart cannot be saved with its query as `mark` names it: its columns were chosen from another run's rows. */
  async function misfit(p: Panel, mark: string): Promise<string> {
    if (!compute) return usable.isPending ? e.problemWait() : e.problemNoCompute();
    const draft = draftOf(p.source);
    if (draft?.state === "starting") return e.problemWait();
    if (draft?.saved !== mark) {
      await drafts.start(p.source, compute, d);
      return e.problemChanged();
    }
    try {
      const id = draft.state === "ran" ? (draft.run.statement_id ?? undefined) : undefined;
      if (id === undefined) throw new Error("it did not run");
      const { state } = await client.fetchQuery({ ...panelStatementQuery(ws, id), staleTime: 0 });
      if (!isTerminal(state)) return e.problemWait();
      if (state !== "succeeded") throw new Error("it did not end well");
      const { viz } = p;
      const needs =
        viz.type === "number" ? [viz.value] : viz.type === "bar" || viz.type === "line" ? [viz.x, ...viz.y] : [];
      if (needs.length === 0) return "";
      const { columns } = await client.fetchQuery(panelRowsQuery(ws, id, MOST[viz.type], true));
      const column = needs.find((name) => columnIndex(columns, name) < 0);
      if (column !== undefined) return e.problemColumn({ column });
      // As the choice of a column offers it: what is drawn over the other axis is a number.
      const drawn = viz.type === "number" ? [viz.value] : viz.type === "bar" || viz.type === "line" ? viz.y : [];
      const words = drawn.find((name) => !isNumeric(columns[columnIndex(columns, name)]?.type ?? ""));
      return words === undefined ? "" : e.problemNoNumber({ column: words });
    } catch {
      await drafts.start(p.source, compute, d);
      return e.problemNotRead();
    }
  }
  const tried = new Tried(untrack(() => ws));
  /** Why a chart cannot be saved though it ran with the values chosen here: with the saved ones it does not. */
  async function unfitAtStart(p: Panel, mark: string, query: unknown): Promise<string> {
    const at = Date.now();
    const begins = withValues(query, d, { range: null, variables: {} }, at);
    if (!compute || !complete(begins) || same(begins, withValues(query, d, choices, at))) return "";
    const ended = await tried.run(JSON.stringify([p.source, compute, valuesOf(d), mark]), begins, compute);
    if (ended === null) return "";
    return "runs" in ended ? e.problemStartWait() : e.problemStart({ error: ended.error });
  }
  /**
   * Read again right before the save. A filter or the period may have gone with somebody else's version after the chart
   * was added; it is checked with what is saved, as whoever opens the dashboard gets it, not with the period and the
   * values chosen on the page. And the query itself may have changed, or the compute: the chart's columns were chosen from
   * the rows of an older run, so it runs again to be looked at, and is saved once its new rows are there and have those
   * columns. Where other values than the saved ones are chosen here, it also has to end well with the saved ones.
   */
  async function lackingNow(): Promise<{ title: string; problem: string }[]> {
    const found = await Promise.all(
      d.panels.map(async (p) => {
        if (p.source.type !== "saved_query" || stored(p)) return [];
        try {
          const query = await client.fetchQuery({ ...savedQueryQuery(ws, p.source.name), staleTime: 0 });
          const has = (variables: Choices["variables"]) =>
            complete(withValues(query.document, d, { range: null, variables }, Date.now()));
          if (!has({})) {
            const problem = has(choices.variables) ? e.problemChosen() : e.problemLacks();
            return [{ title: nameOf(p), problem }];
          }
          const mark = savedMark(query);
          const ran = ranAs(p.source, mark);
          if (ran === undefined || fits[p.id] !== ran) {
            const problem = await misfit(p, mark);
            if (problem) return [{ title: nameOf(p), problem }];
            if (ran !== undefined) fits = { ...fits, [p.id]: ran };
          }
          const problem = await unfitAtStart(p, mark, query.document);
          return problem ? [{ title: nameOf(p), problem }] : [];
        } catch {
          // Whether it still fits is not known, and the server does not look.
          return [{ title: nameOf(p), problem: e.problemUnread() }];
        }
      }),
    );
    return found.flat();
  }
  /**
   * The stored charts and filters whose rows the period that is new here would change. They were compared when a chart
   * brought it; somebody may have given a query times of its own since, and that is no newer version of the dashboard.
   */
  async function retimedNow(): Promise<{ title: string; problem: string }[]> {
    if (savedD.time_range !== null || d.time_range === null) return [];
    const own = await ownTimes(d.panels.filter(stored), d.variables);
    // Who was told of other rows was not told of none: a query can have changed since.
    return [
      ...broken(own),
      ...own
        .filter((one) => !one.breaks && !told.includes(one.id))
        .map(({ name }) => ({ title: name, problem: e.problemTimes() })),
    ];
  }
  async function done() {
    if (saving) return;
    lacking = [];
    failed = null;
    clashes = null;
    retimed = [];
    target = null;
    if (dirty) {
      checked = problems(doc).length > 0;
      if (checked) return;
      saving = true;
      try {
        lacking = (await Promise.all([lackingNow(), retimedNow()])).flat();
        if (lacking.length > 0) {
          // As a save that fails: the person stays with it.
          target = null;
          return;
        }
        const next = await saveDashboard(ws, id, saved.version, doc);
        keep(next);
        doc = next.document as Raw;
        await onSaved();
      } catch (error) {
        // It is not saved: the person stays with it, wherever they were going.
        target = null;
        if (error instanceof ApiError && error.status === 412) await takeIn();
        else failed = error;
        return;
      } finally {
        saving = false;
      }
    }
    passing = true;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started while it was saved
    if (target) await goto(target);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the page's own address, from the page
    else await goto(back, { replace: true, reset: false });
  }
  /**
   * What only one side added while the other gave the dashboard its first period: nobody has compared the two, so those
   * with times of their own are named.
   */
  async function retimedBy(theirs: Dashboard, both: Dashboard): Promise<OwnTimes[]> {
    const without = [d, theirs].find((side) => side.time_range === null);
    if (savedD.time_range !== null || both.time_range === null || !without) return [];
    const panels = without.panels.filter(
      (p) => !savedD.panels.some((was) => was.id === p.id && same(was.source, p.source)),
    );
    const variables = without.variables.filter(
      (v) => !savedD.variables.some((was) => was.name === v.name && same(was.kind, v.kind)),
    );
    return ownTimes(panels, variables, both);
  }
  /** Somebody saved meanwhile: their version with the changes made here on top, to be looked at and saved again. */
  async function takeIn() {
    try {
      const theirs = await client.fetchQuery({ ...dashboardQuery(ws, id), staleTime: 0 });
      const both = merge(saved.doc, doc, theirs.document as Raw);
      const own = await retimedBy(readDashboard(theirs.document), readDashboard(both.doc));
      const others = own.filter((one) => !one.breaks);
      retimed = others.map((one) => one.name);
      told = [...told, ...others.map((one) => one.id)];
      lacking = broken(own);
      doc = both.doc;
      clashes = both.clashes.map((c) => c.name);
      keep(theirs);
    } catch (error) {
      failed = error;
    }
  }

  // ---- Leaving ----
  let asking = $state(false);
  let target: URL | null = null;
  let passing = false;
  beforeNavigate(({ willUnload, cancel, to }) => {
    if (passing || (!dirty && !saving) || leavesSession(to)) return;
    cancel();
    if (willUnload || !to) return;
    target = to.url;
    // What is being saved cannot be left unsaved any more: the move goes on when the answer is there.
    if (!saving) asking = true;
  });
  function leave() {
    asking = false;
    if (!target) return;
    passing = true;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started, let through
    void goto(target);
  }

  const FORMS: Readonly<Record<Viz["type"], () => string>> = {
    number: e.formOne,
    line: e.formLine,
    bar: e.formBar,
    table: e.formTable,
    text: e.textRow,
    unknown: panelText.unknownTitle,
  };
</script>

{#snippet row(name: string, body: string, press: () => unknown)}
  <li>
    <div><b>{name}</b><span>{body}</span></div>
    <button
      type="button"
      class="k-btn k-btn--ghost k-btn--icon"
      aria-label={e.addNamed({ title: name })}
      onclick={() => void press()}
    >
      <Icon name="plus" small />
    </button>
  </li>
{/snippet}

<PageHead {title} back={{ href: resolve("/(app)/w/[ws]/dashboards", { ws }), label: m.title() }}>
  {#snippet actions()}
    <button type="button" class="k-btn k-btn--ghost" disabled={!dirty || saving} onclick={reset}>{e.reset()}</button>
    <button type="button" class="k-btn k-btn--primary" disabled={saving} onclick={done}>
      {saving ? e.saving() : e.done()}
    </button>
  {/snippet}
</PageHead>

{#if denied}
  <div class="k-callout k-callout--warn stack" role="alert"><b>{e.deniedTitle()}</b><span>{e.denied()}</span></div>
{:else if failed}
  <ErrorState error={failed} title={e.saveFailed()} onRetry={done} />
{/if}
{#if clashes}
  <div class="k-callout k-callout--warn stack" role="alert">
    <b>{e.clashTitle()}</b>
    <span>{clashes.length ? e.clashBody({ names: clashes.join(", ") }) : e.clashNone()}</span>
    {#if retimed.length}<span>{e.clashPeriod({ names: retimed.join(", ") })}</span>{/if}
  </div>
{/if}
{#if full}<div class="k-callout k-callout--warn stack" role="alert"><b>{full}</b></div>{/if}
{#if wrong.length || lacking.length}
  <div class="k-callout k-callout--warn stack" role="alert">
    <b>{e.problemsTitle()}</b>
    <ul>
      {#each wrong as p, i (i)}<li>{problemText(p, d)}</li>{/each}
      {#each lacking as one, i (i)}<li>{e.goToPanel(one)}</li>{/each}
    </ul>
  </div>
{/if}
{#if error && !noCompute(error)}<ErrorState {error} onRetry={retry} />{/if}
<span class="sr-only" aria-live="polite">{said}</span>

<!-- What is changed while it is being saved would be lost with the answer. -->
<div class="db-arrange" inert={saving}>
  {#if d.panels.length === 0}
    <Empty title={m.noPanelsTitle()} body={e.emptyChange()} icon="dash" />
  {:else}
    <div
      class="db-flow db-flow--placed db-flow--change"
      role="presentation"
      bind:this={grid}
      onpointerdown={grab}
      onpointermove={pull}
      onpointerup={() => (held = null)}
      onpointercancel={() => (held = null)}
    >
      {#each d.panels as p, i (p.id)}
        {#snippet tools()}
          <span class="db-dots" aria-hidden="true"><Icon name="dots" small /></span>
          <span class="db-tools">
            <button
              type="button"
              class="k-btn k-btn--ghost k-btn--icon db-step"
              id={buttonId("up", p.id)}
              aria-label={e.moveEarlier({ title: nameOf(p) })}
              disabled={i === 0}
              onclick={() => move(p, -1)}
            >
              <Icon name="up" small />
            </button>
            <button
              type="button"
              class="k-btn k-btn--ghost k-btn--icon db-step"
              id={buttonId("down", p.id)}
              aria-label={e.moveLater({ title: nameOf(p) })}
              disabled={i === d.panels.length - 1}
              onclick={() => move(p, 1)}
            >
              <Icon name="cd" small />
            </button>
            <button
              type="button"
              class="k-btn k-btn--ghost k-btn--icon"
              id={buttonId("remove", p.id)}
              aria-label={e.removeNamed({ title: nameOf(p) })}
              onclick={() => remove(p)}
            >
              <Icon name="x" small />
            </button>
          </span>
        {/snippet}
        {#snippet corner()}
          <!-- A separator that is moved is a widget, and has its value. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
          <div
            class="db-width"
            role="separator"
            tabindex="0"
            aria-orientation="vertical"
            aria-label={e.widthOf({ title: nameOf(p) })}
            aria-valuemin={flow.LEAST_WIDTH}
            aria-valuemax={GRID_COLUMNS}
            aria-valuenow={p.grid.w}
            onkeydown={(event) => widthKey(event, p)}
          ></div>
        {/snippet}
        <Tile
          {ws}
          panel={p}
          run={runOf(p)}
          hint={hintOf(p)}
          renewing={false}
          {now}
          retry={() => (ranFor(run, versions, savedD, p) ? retry() : start(p.source))}
          chosen={held?.id === p.id}
          {tools}
          {corner}
          flow
          lines={lines.get(p.id)}
          still
        />
      {/each}
    </div>
  {/if}
  <aside class="db-add" aria-labelledby="{uid}-add">
    <h2 id="{uid}-add">{e.addTo()}</h2>
    <ul>
      {#each removed as p (p.id)}{@render row(nameOf(p), FORMS[p.viz.type](), () => putBack(p))}{/each}
      {@render row(e.textRow(), e.textRowBody(), () => (adding = "text"))}
    </ul>
    <button type="button" class="k-btn" id="{uid}-new" onclick={() => (adding = "chart")}>{e.newFromQuery()}</button>
    <a href={resolve("/(app)/w/[ws]/dashboards/[dashboard]/edit", { ws, dashboard: id })}>{e.moreSettings()}</a>
  </aside>
</div>

{#if adding === "chart"}
  <NewChart
    {ws}
    {now}
    {draftOf}
    noCompute={!compute && !usable.isPending}
    waiting={waiting !== null}
    start={(source) => (compute ? start(source) : (waiting = source))}
    {add}
    close={() => (adding = null)}
  />
{:else if adding === "text"}
  <NewText {add} close={() => (adding = null)} />
{/if}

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
