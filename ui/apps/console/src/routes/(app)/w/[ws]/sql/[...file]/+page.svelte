<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- SQL editor, `/w/{ws}/sql` and `/w/{ws}/sql/query:{name}` (wireframe sql-editor.html; UI1-5a: editor, run, cancel, grid).
     Run (Ctrl Enter) sends the statement, or the selection, to the compute of the picker through `platformd`'s
     temporary statement routes (computes section 10, BP4, task HQ1-1; this page never talks to a compute directly while
     they are the path). The state is read every 2 s; Cancel is there from the first
     moment; the rows are read a page at a time as the grid scrolls, up to the console's hold. Without a compute the
     person may use, the editor is read-only and Run is absent. A
     finished run shows its cost when the install prices computes, and its whole result downloads as CSV or Parquet.
     `/w/{ws}/sql` is the new query: its text stays while the console is open and is never written by itself. "Save"
     gives it a name as a saved query, which opens at `query:<name>`, where every edit is written 2 s after the last
     keystroke. One that somebody else saved since it was opened stops the saving until the person opens their version
     or saves theirs as a copy. "Schedule" makes a
     job of it. A finished result shows its rows; its chart, plan (the query record's, read when it opens) and messages
     (the statement's steps and figures) are other views of it, chosen on the line above. With more than one query open,
     tabs over the page hold the saved queries (and the new one); the list and the tab that showed are remembered per workspace, so `/w/{ws}/sql`
     opens that tab again; a closed tab comes back with the reopen button or Alt Shift T. `?line=` (and `column=`) puts
     the cursor there once the file is open. "…" shares the text of the query, tags it and shows
     the person's last queries. The tables are the frame's left section and the
     history its right one; on a phone both open over the page, and the actions are a bar at the bottom. -->
<script module lang="ts">
  const LOGIN = "/(public)/login";
  // The ids of the saved queries read or made here, by workspace and path: a name may be another query's later. Of every
  // page, so an answer that comes after its page is gone knows that too.
  const ids: Record<string, string> = {};

  // "Save" and "Schedule": the window that shows, with the query and its text as they were when it opened. Its answer
  // may come after the window was cancelled, or while another query or workspace shows.
  type Asked = {
    what: "save" | "schedule";
    ws: string;
    sql: string;
    from: string;
    /** The id of the saved query it is of: another one may get its name before the answer. */
    query?: string;
    /** Which new query it is of, when it is of one. */
    turn: number;
    /** What a saved query declares with the text, and what a job binds. */
    like?: { parameters: ReturnType<QueryValues["declared"]> };
    parameters?: { name: string; value: string }[];
  };
  // The ones without an answer, also when their window was cancelled or their page was left: a query that gets another
  // path meanwhile goes on under that one.
  let asks: Asked[] = [];
  // Typing of the person before is not written for the one who signed in after them.
  onOtherPerson(() => {
    for (const path in ids) delete ids[path];
    for (const w in warnedOf) delete warnedOf[w];
    asks = [];
  });
  // A new query's text is kept in this window only, also while another page shows. Text of the console's own is no loss.
  const unsavedDraft = (w: string) => !!drafts[w]?.trim() && drafts[w] !== starterOf(w, "");
  // By workspace, the text a person went to sign in with after the window said it may be lost: no second question there.
  const warnedOf: Record<string, string | undefined> = {};
  globalThis.addEventListener?.("beforeunload", (e) => {
    if (leavesSession(null)) return;
    const signingIn = page.route.id === LOGIN;
    if (Object.keys(drafts).some((w) => unsavedDraft(w) && !(signingIn && warnedOf[w] === drafts[w])))
      e.preventDefault();
  });
</script>

<script lang="ts">
  import "#lib/sql/sql.css";
  import { onDestroy, tick, untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { beforeNavigate, goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createInfiniteQuery, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import ComputePicker from "#lib/computes/ComputePicker.svelte";
  import { touch } from "#lib/ui/pointer.ts";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { badgeClass, COMPUTE_STOPPED, stoppedRun } from "#lib/computes/model.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import { layout } from "#lib/frame/section-layout.svelte.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as sectionWords from "#lib/i18n/gen/sections.ts";
  import * as q from "#lib/i18n/gen/sql-save.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import type { Snippet } from "svelte";
  import { loadPart } from "#lib/nav.ts";
  import { keys } from "#lib/query.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import {
    canRun,
    costText,
    durationText,
    editorPosition,
    elapsedMs,
    errorPosition,
    failedCompute,
    failureBody,
    heldRows,
    EMPTY_PAGE_PAUSE_MS,
    HOLD_ROWS,
    nextPageRead,
    rowsLine,
    placeOf,
    resultProblem,
    isTerminal,
    progressText,
    runText,
    type ResultView,
  } from "#lib/sql/model.ts";
  import {
    drafts,
    draftAsked,
    draftTurn,
    changeJobsMade,
    forgetJob,
    jobOfQuery,
    draftValues,
    endDraft,
    givenValues,
    jobsMade,
    onDraftAdded,
    onJobsMade,
    startDraft,
    starterOf,
    startText,
  } from "#lib/sql/drafts.ts";
  import { cancelStatement, resultQuery, runStatement, statementQuery } from "#lib/sql/queries.ts";
  import { Autosave, encodePath, isManaged, type SaveIo, type SaveState } from "#lib/sql/saved.ts";
  import FileTabs from "#lib/sql/FileTabs.svelte";
  import { closeTab, DRAFT, openTab, parseTabs, pushClosed, renameTab, reopen, storeTabs } from "#lib/sql/tabs.ts";
  import { onOtherPerson, personIs, samePerson, sameSession } from "#lib/person.ts";
  import { capabilitiesQuery, meQuery, workspaceIdQuery } from "#lib/session.ts";
  import { rememberSqlTabs, sqlTabs } from "#lib/prefs.ts";
  import type { Bound, QueryValues } from "#lib/sql/query-values.svelte.ts";
  import CatalogTree from "#lib/catalog/CatalogTree.svelte";
  import type { QueryRecord } from "#lib/queries/model.ts";
  import { nameOfTitle, savedQueryIo, savedQueryName, savedQueryPath, titleOf } from "#lib/sql/saved-query.ts";
  import { moveJob, withJob, withoutJob, type Jobs, type Made } from "#lib/sql/scheduled.ts";
  import ResultViews from "#lib/sql/ResultViews.svelte";
  import SqlEditor from "#lib/sql/SqlEditor.svelte";
  import SqlError from "#lib/sql/SqlError.svelte";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const live = getLive();
  $effect(() => live?.watch(["compute.state"]));

  const workspaceId = createQuery(() => workspaceIdQuery(ws));
  const usable = createQuery(() => usableComputesQuery(ws));
  // A schedule is a job: it is offered where the server has Jobs and the person may make one.
  const caps = createQuery(() => capabilitiesQuery(ws));
  const canSchedule = $derived((caps.data?.menu.includes("jobs") && caps.data.create.includes("job")) ?? false);
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const noCompute = $derived(usable.isSuccess && !wsDefault.isPending && compute === null);

  let editor = $state<SqlEditor>();
  const starter = () => (touch() ? m.starterTouch() : m.starter());
  const phone = new MediaQuery("(max-width: 767px)");
  // The tables stand in the frame's left section, where a row's name goes in at the cursor, and the history in its
  // right one. A phone has no room for either: each opens over the page.
  let historyOpen = $state(false);
  let shown = $state<"tables" | "history">();
  let drawer = $state<HTMLDialogElement>();
  showSection("left", () => (phone.current ? undefined : { label: m.catalogTreeLabel(), body: browse }));
  showSection("right", () => (historyOpen && !phone.current ? { label: q.history(), body: past } : undefined));
  $effect(() => {
    if (shown) drawer?.showModal();
  });
  $effect(() => {
    if (!phone.current) shown = undefined;
  });
  function showHistory(): void {
    if (phone.current) {
      shown = "history";
      return;
    }
    historyOpen = true;
    // The person may have closed the right section on another page.
    void tick().then(() => {
      if (layout.width.right === 0) layout.toggle("right");
    });
  }
  // Closed first: the closing gives the focus back to the button, and the editor takes it from there.
  function insert(text: string): void {
    drawer?.close();
    editor?.insert(text);
  }
  let hasSelection = $state(false);

  // Sharing gives the text alone: a result is read from its compute, and a query's record is its runner's.
  let sharing = $state(false);
  let shareText = $state("");
  let shared = $state<"copied" | "failed">();
  function share(): void {
    shareText = editor?.read().doc ?? "";
    shared = undefined;
    sharing = true;
  }
  async function copyShared(): Promise<void> {
    try {
      await navigator.clipboard.writeText(shareText);
      shared = "copied";
    } catch {
      shared = "failed";
    }
  }

  // The tab's query: `file` is the route's `query:<name>`, "" for the new one.
  const file = $derived(page.params.file ?? "");
  let saveState = $state<SaveState>("idle");
  // The last save was refused because a project manages the query.
  let managed = $state(false);
  let opening = $state(false);
  let missing = $state(false);
  let openError = $state<unknown>();
  // The saved query is another person's, and this one may only read it.
  let locked = $state(false);
  // The values of the parameters the open query declares, and the parameters its text reads now.
  let values = $state.raw<QueryValues>();
  const valued = $derived.by(() => {
    void docVersion;
    return values?.used(editor?.read().doc ?? "") ?? [];
  });
  let save: Autosave | undefined;
  let openedKey: string | undefined;
  let openToken = 0;
  // The page is gone: an answer that comes later changes nothing of it.
  let gone = false;
  // Counts the editor's texts: every edit and every open. A run's failed position belongs to the text it ran from.
  let docVersion = $state(0);
  // What is held, and what this browser remembers, is one person's: it shows once the console knows who this is.
  const me = createQuery(() => meQuery());
  const waits = $derived(me.isPending);
  // The page is one person's from then on (`+layout.svelte`).
  let person = $state("");
  // Nor is anything typed for a person the console could not learn: the next one known may be another.
  const unknown = $derived(me.isError && !me.data);
  // Another person signed in elsewhere while the page is open: nothing typed is written for them (`+layout.svelte`
  // then starts the page afresh).
  onDestroy(
    onOtherPerson(() => {
      save?.drop();
      signedOut = undefined;
    }),
  );
  // Nor does anything run in their name.
  const same = samePerson();
  // The editor holds no text Run may send: opening, missing or failed to open.
  const fileBlocked = $derived(waits || unknown || opening || missing || openError !== undefined);

  // The tabs: the keys of saved queries in order, `DRAFT` for the new query. A workspace's first address
  // without a file opens the tab that showed last time, unless it names a table to start from (`?from=`).
  const given = $derived(file === DRAFT ? startText(page.url.searchParams.get("from") ?? "") : undefined);
  // The line an address names: a link from a failed task or a check.
  const place = $derived(placeOf(page.url.searchParams));
  function toPlace(): void {
    if (place) editor?.mark(place.line, place.column, true);
  }
  // The titles of the saved queries this page opened or saved, by their tabs' paths.
  let titles = $state<Record<string, string>>({});
  const nameOf = (path: string) => (path === DRAFT ? m.newQuery() : (titles[path] ?? savedQueryName(path) ?? path));
  const isSaved = $derived(savedQueryName(file) !== undefined);

  let asking = $state.raw<Asked>();
  function ask(what: Asked["what"]): void {
    const sql = editor?.read().doc ?? "";
    if (what === "schedule" && lacksValue(sql)) return;
    asking = {
      what,
      ws,
      sql,
      from: file,
      query: idOf(ws, file),
      turn: draftTurn(ws),
      ...(what === "schedule" ? values?.forJob(sql) : values && { like: { parameters: values.declared(sql) } }),
    };
    asks.push(asking);
  }
  function answered(asked: Asked): void {
    asks = asks.filter((a) => a !== asked);
    if (asking === asked) asking = undefined;
  }
  function cancelled(asked: Asked, sending: boolean): void {
    if (sending) asking = undefined;
    else answered(asked);
  }
  // The jobs made here, by the path of the query they were made from.
  let jobs = $derived(jobsMade(person, ws));
  $effect(() => onJobsMade(() => (jobs = jobsMade(person, ws))));
  const idOf = (w: string, path: string): string | undefined => ids[`${w}\n${path}`];
  // A saved query has its job also where its workspace got another name since.
  const made = $derived(jobs[file] ?? jobOfQuery(person, idOf(ws, file)));
  const changeJobs = (w: string, change: (held: Jobs) => Jobs): void => changeJobsMade(person, w, change);

  // The new query is the saved query from now on.
  // Once the window was cancelled, or another query shows, or the text is another one, the query stays as it is: the
  // saved one is only in the list.
  async function savedAs(asked: Asked, query: { id: string; name: string }, title: string, at: string): Promise<void> {
    const { ws: w, from } = asked;
    const path = savedQueryPath(query.name);
    void client.invalidateQueries({ queryKey: ["w", w, "saved-query"] });
    const shows = !gone && asking === asked && w === ws && file === from;
    answered(asked);
    if (!shows || editor?.read().doc !== asked.sql) return;
    // Another workspace has the name of this page by now: the query opens where it was saved.
    if (at !== w) {
      ids[`${at}\n${path}`] = query.id;
      if (values) givenValues[query.id] = values;
      // Its job goes with it, also one that is still being made.
      const job = jobs[from];
      if (job) {
        changeJobs(w, (held) => withoutJob(held, from));
        changeJobs(at, (held) => withJob(held, path, { ...job, query: query.id }));
      }
      for (const other of asks)
        if (other.ws === w && other.from === from && (from !== DRAFT || other.turn === asked.turn))
          Object.assign(other, { ws: at, from: path, query: query.id });
      if (from === DRAFT) endDraft(w);
      return go(at, path);
    }
    titles[path] = title;
    ids[`${w}\n${path}`] = query.id;
    if (ranFile === from && !reopened) ranFile = path;
    if (values) givenValues[query.id] = values;
    changeJobs(w, (held) => moveJob(held, from, path, query.id));
    // One of an earlier new query, whose place this one took, stays without a query.
    for (const other of asks)
      if (other.ws === w && other.from === from && (from !== DRAFT || other.turn === asked.turn)) {
        other.from = path;
        other.query = query.id;
      }
    if (from === DRAFT) {
      endDraft(w);
      setTabs(w, renameTab(tabs, from, path), path);
    }
    await go(w, path);
    editor?.focus();
  }
  function scheduled(asked: Asked, job: { id: string; expression: string; ws: string }): void {
    answered(asked);
    // Another query took the place of the new one meanwhile: the job does not run that.
    if (asked.from === DRAFT && asked.turn !== draftTurn(asked.ws)) return;
    // Nor when another one has the name now.
    const { query } = asked;
    if (idOf(asked.ws, asked.from) !== query) return;
    changeJobs(asked.ws, (held) =>
      withJob(held, asked.from, { job: job.id, expression: job.expression, ws: job.ws, ...(query && { query }) }),
    );
  }

  let tagOpen = $state(false);
  let view = $state<ResultView>("rows");
  let tabs = $state<string[]>([]);
  let closed = $state<string[]>([]);
  let tabsWs: string | undefined;

  function go(w: string, path: string): Promise<void> {
    return goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws: w, file: encodePath(path) }));
  }

  function setTabs(w: string, next: string[], active: string) {
    tabs = next;
    rememberSqlTabs(person, w, storeTabs(next, active));
  }

  $effect.pre(() => {
    const [w, f, id] = [ws, file, me.data?.id];
    if (id === undefined) return;
    untrack(() => {
      person = id;
      const asked = f === DRAFT && draftAsked.delete(w);
      if (w !== tabsWs) {
        tabsWs = w;
        closed = [];
        const r = parseTabs(sqlTabs(person, w));
        tabs = r.tabs;
        if (f === DRAFT && given === undefined && !asked && r.active !== undefined && r.active !== DRAFT) {
          void goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws: w, file: encodePath(r.active) }), {
            replace: true,
          });
          return;
        }
      }
      setTabs(w, openTab(tabs, f), f);
    });
  });

  function closeFile(path: string) {
    const close = () => {
      const r = closeTab(tabs, path, file);
      closed = pushClosed(closed, path);
      setTabs(ws, r.tabs, r.next);
      return r.next !== file ? go(ws, r.next) : undefined;
    };
    if (path !== file || !holds(save)) void close();
    else whenWritten(save, close);
  }

  function reopenFile() {
    const r = reopen(closed, tabs);
    closed = r.closed;
    if (r.path !== undefined) void go(ws, r.path);
  }

  // `target`: where a saved query is written, set once it has been read. The new query is never written.
  type Target = { io?: SaveIo };
  function makeSave(w: string, f: string, target: Target): Autosave {
    // The tab's key: the query's until "Save as a copy" moves the tab to the copy.
    let at = f;
    const a: Autosave = new Autosave({
      io: {
        write: async (path, text, token, mine) => {
          if (!target.io) throw new Error("this query was not read yet");
          return target.io.write(path, text, token, mine);
        },
      },
      starter: starterOf(w, starter()),
      onState: (st, error) => {
        if (save !== a) return;
        saveState = st;
        managed = isManaged(error);
        if (st === "saved") stuck = undefined;
      },
      // A copy: the tab goes on with it. No job comes along: that runs the text of the query it was made from.
      onPath: (path) => {
        if (save !== a || gone || w !== ws) return;
        // The title `savedQueryIo` gives a copy.
        titles[path] = `${nameOf(at)} (copy)`;
        const [from, to] = [idOf(w, at), idOf(w, path)];
        const known = from && givenValues[from];
        if (known && to) {
          // The fields that show go on with the text, so the query it left takes new ones of the same values.
          givenValues[to] = known;
          givenValues[from] = known.with();
        }
        setTabs(w, renameTab(tabs, at, path), path);
        closed = closed.map((p) => (p === at ? path : p));
        at = path;
        void goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws: w, file: encodePath(path) }), {
          replace: true,
          reset: false,
        });
      },
    });
    return a;
  }

  // Opens what the address names: a saved query, or the workspace's new one. The last tab's unsaved typing
  // is written first (its own query, its own token). An address our own save moved to opens nothing.
  async function open(w: string, f: string, force = false) {
    if (!editor) return;
    if (!force && f !== "" && save?.path === f) return;
    const old = save;
    const token = ++openToken;
    docVersion++;
    if (f === DRAFT && given !== undefined) {
      if (startDraft(w, given, starter())) changeJobs(w, (held) => withoutJob(held, DRAFT));
      // Said once: a reload or Back must not add it again.
      void goto(resolve("/(app)/w/[ws]/sql/[...file]", { ws: w, file: "" }), { replace: true, reset: false });
    }
    const target: Target = {};
    save = makeSave(w, f, target);
    void old?.flush();
    missing = false;
    openError = undefined;
    stuck = undefined;
    saveState = "idle";
    locked = false;
    values = f === DRAFT ? draftValues[w] : undefined;
    if (f === "") {
      opening = false;
      const text = drafts[w] ?? starter();
      if (editor.read().doc !== text) editor.replace(text);
      save.change(text);
      return;
    }
    const query = savedQueryName(f);
    if (query === undefined) {
      // Blocked before it is emptied: the empty text is not the person's typing.
      missing = true;
      editor.replace("");
      return;
    }
    opening = true;
    editor.replace("");
    try {
      const r = await readQuery(w, f, query, target);
      if (token !== openToken) return;
      locked = !r.changeable;
      values = r.values;
      save.opened(f, r.text, r.token);
      editor.replace(r.text);
      if (place) {
        // The editor takes the cursor only once it may be written in.
        opening = false;
        await tick();
        if (token === openToken) toPlace();
      }
    } catch (e) {
      if (token !== openToken) return;
      if (e instanceof ApiError && e.status === 404) missing = true;
      else openError = e;
    } finally {
      if (token === openToken) opening = false;
    }
  }

  /** Reads a saved query afresh: the text shown is the one its next save goes over. */
  async function readQuery(w: string, path: string, name: string, target: Target) {
    const [{ savedQueryQuery, sqlOf }, { readQuery: readText }] = await Promise.all([
      loadPart(() => import("#lib/dashboards/saved.ts")),
      loadPart(() => import("#lib/alerts/query.ts")),
    ]);
    const found = await client.fetchQuery({ ...savedQueryQuery(w, name), staleTime: 0 });
    target.io = savedQueryIo(w, found, (written, isNew) => {
      const at = `${w}\n${savedQueryPath(written.name)}`;
      // Another query has the name by now: this answer is of the one that is gone.
      if (!isNew && ids[at] !== written.id) return;
      ids[at] = written.id;
      // The dashboard's editor reads the same entry; one that is not held is read when it is asked for.
      // A write of a page left long ago may answer after a newer one.
      client.setQueryData<typeof written>(
        savedQueryQuery(w, written.name).queryKey,
        (held) => held && (!isNew && (held.id !== written.id || held.version > written.version) ? held : written),
      );
      if (isNew) void client.invalidateQueries({ queryKey: ["w", w, "saved-query"] });
    });
    titles[path] = titleOf(found);
    ids[`${w}\n${path}`] = found.id;
    // The job of a query that had this name before runs that one's text.
    if ((jobsMade(person, w)[path]?.query ?? found.id) !== found.id) changeJobs(w, (held) => withoutJob(held, path));
    // By its id the query has one from before its workspace got this name.
    else if (w === ws) jobs = jobsMade(person, w);
    const { parameters } = readText(found.document);
    let values: QueryValues | undefined;
    if (parameters.length > 0) {
      const part = await loadPart(() => import("#lib/sql/query-values.svelte.ts"));
      values = new part.QueryValues(parameters, givenValues[found.id]?.typed);
      givenValues[found.id] = values;
    } else delete givenValues[found.id];
    return {
      text: sqlOf(found),
      token: String(found.version),
      changeable: found.privileges.includes("WRITE"),
      values,
    };
  }

  /** Whether the text reads a parameter that has no value: then its field says so and takes the focus. */
  function lacksValue(text: string): boolean {
    const name = values?.missing(text);
    if (name === undefined) return false;
    void tick().then(() => document.getElementById(`sqlx-value-${name}`)?.focus());
    return true;
  }

  /** The text of a query this person may not change goes into the new query, with its values. */
  async function copyToEdit(): Promise<void> {
    const [w, own] = [ws, values];
    // The job of the text that was there does not run this one.
    if (startDraft(w, editor?.read().doc ?? "", starter(), own)) changeJobs(w, (held) => withoutJob(held, DRAFT));
    if (own) draftValues[w] = own.with(draftValues[w]);
    await go(w, DRAFT);
    editor?.focus();
  }

  $effect(() => {
    const key = `${ws}\n${file}`;
    if (unknown) untrack(() => personIs(null));
    if (!editor || waits || unknown || key === openedKey) return;
    openedKey = key;
    const [w, f] = [ws, file];
    untrack(() => void open(w, f));
  });

  // Another line of the query that is open already. One still opening goes to its line itself.
  // Read as text: another change of the address (a tab, a panel) is not another line, and must not move the cursor.
  const placeKey = $derived(place && `${place.line}:${place.column ?? ""}`);
  $effect(() => {
    if (!placeKey) return;
    untrack(() => {
      if (!opening && file !== "" && save?.path === file) toPlace();
    });
  });

  // Run again from Queries may add to this workspace's new query while it shows here: the editor read `drafts`
  // when it opened, so it takes the new text now, or its next edit would write the older text over it.
  $effect(() =>
    onDraftAdded((w) => {
      if (w !== ws || file !== DRAFT) return;
      draftAsked.delete(w);
      if (!editor || save?.path || opening) return;
      const text = drafts[w] ?? starter();
      if (editor.read().doc !== text) editor.replace(text);
      save?.change(text);
    }),
  );

  // With no text there is nothing to run, and what went wrong before is no longer about anything here.
  let blank = $state(false);
  $effect(() => {
    if (editor) blank = editor.read().doc.trim() === "";
  });
  function edited(text: string) {
    docVersion++;
    blank = text.trim() === "";
    if (blank && !busy) {
      callError = undefined;
      runNotFound = false;
      if (s?.state === "failed") runId = undefined;
    }
    if (opening || missing || locked || openError !== undefined) return;
    // The console's own text is not the person's: what comes into the new query takes its place.
    if (!save?.path) {
      if (text === starter()) delete drafts[ws];
      else drafts[ws] = text;
    }
    save?.change(text);
  }

  // Moving within the console writes at once; leaving it with typing not yet written asks the browser's question.
  // A saved query's tab is left only once its text is written: the next visit reads the stored text, so typing a failed
  // save or a conflict holds would be dropped without a word. Then the tab stays, says so, and offers to leave
  // anyway. The new query is never held: `drafts` keeps its text.
  // `saving`: the write is still on its way after HOLD_SLOW_MS (the tab says so rather than doing nothing visible).
  let stuck = $state<{ move: () => unknown; saving: boolean }>();
  let passing = false;
  // A held Back or Forward played again: that history move is not held a second time.
  let passTo: string | undefined;
  const HOLD_SLOW_MS = 1500;
  // The session ended while the new query shows with text that is not saved: how to go on to the sign-in page.
  let signedOut = $state<() => unknown>();

  function holds(a: Autosave | undefined): a is Autosave {
    return !!a?.path && a.unsaved;
  }

  function pass(move: () => unknown) {
    stuck = undefined;
    passing = true;
    void Promise.resolve(move()).finally(() => (passing = false));
  }

  function whenWritten(a: Autosave, move: () => unknown) {
    let done = false;
    const slow = setTimeout(() => {
      if (!done && save === a && !stuck) stuck = { move, saving: true };
    }, HOLD_SLOW_MS);
    void a.flush().then(() => {
      done = true;
      clearTimeout(slow);
      if (save !== a || left === a || gone) return;
      if (a.unsaved && (a.state === "failed" || a.state === "conflict")) stuck = { move, saving: false };
      // Typed while the write was on its way: that is written too before the tab moves.
      else if (a.unsaved) whenWritten(a, move);
      else pass(move);
    });
  }

  // "Leave without saving": the tab's typing is dropped, so nothing writes it on the way out.
  let left: Autosave | undefined;
  function leave() {
    const s = stuck;
    if (!s) return;
    left = save;
    save?.drop();
    pass(s.move);
  }

  beforeNavigate((nav) => {
    const { willUnload, cancel, to } = nav;
    if (willUnload) {
      // The new queries are asked for above, whatever page shows.
      if (save?.unsaved && !leavesSession(null)) cancel();
      return;
    }
    const a = save;
    // Our own move to the copy a save made is not a leave.
    const here = to?.route.id === page.route.id && to?.params?.ws === ws && to?.params?.file === a?.path;
    // The replayed move passes once; any other move overtook it, so the next move to that address is held again.
    const replay = passTo !== undefined && to?.url.href === passTo;
    passTo = undefined;
    // To the sign-in page, as the session ended: a write would be refused, and send the page there once more.
    const ended = leavesSession(to);
    if (to?.route.id === LOGIN && !passing && file === DRAFT && unsavedDraft(ws)) {
      cancel();
      const url = to.url;
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move that was held: Kit resolved its URL already
      signedOut = () => goto(url, { replaceState: true });
      return;
    }
    if (passing || replay || !holds(a) || here || !to) {
      if (!ended) void a?.flush();
      return;
    }
    cancel();
    const url = to.url;
    if (ended) {
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move that was held: Kit resolved its URL already
      stuck = { move: () => goto(url, { replaceState: true }), saving: false };
      return;
    }
    // Back or Forward goes the same steps through history once written, so the stack stays as it was.
    const step = nav.type === "popstate" ? nav.delta : undefined;
    whenWritten(a, () => {
      if (step) {
        passTo = url.href;
        history.go(step);
        return;
      }
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- the move the person started, held and resumed: Kit resolved its URL already
      return goto(url);
    });
  });
  $effect(() => () => {
    gone = true;
    save?.dispose();
  });

  // The run of this tab: its id, where the text that ran starts in the editor (a selection's line and column, 0-based),
  // and its text, so the engine's error position (byte offsets into that text) lands on the editor's line.
  let runId = $state<string>();
  let ranFrom = $state({ line: 0, column: 0 });
  let ranText = $state("");
  // The query the shown run was sent from, which its downloads are named after; "" for one of the history.
  let ranFile = $state(DRAFT);
  let ranAgain = $state(false);
  let submitting = $state(false);
  let cancelling = $state(false);
  let callError = $state<unknown>();
  // The run was answered "not found": its compute is gone, or this person may not use it any more. Kept apart from
  // `callError`, which a failed cancel sets too.
  let runNotFound = $state(false);
  let runToken = 0;
  // `docVersion` when the run read the editor; undefined for "Run again", whose text is not the editor's.
  let ranVersion = $state<number>();
  // Cancel pressed while the submission had no id yet: the run token it applies to, sent once the id arrives.
  let cancelQueued: number | undefined;
  // Each cancel call; only the newest clears `cancelling` (an older one may answer after the next run started).
  let cancelSeq = 0;

  // `again`: sent by "Run again" from the last run, not read from the editor, whose text may have changed since.
  type Pending = {
    text: string;
    compute: string;
    tag?: string;
    from: { line: number; column: number };
    again?: boolean;
    /** `docVersion` of the editor text it was read from. */
    version?: number;
    parameters?: Bound;
  };
  // The statement the last run sent: "Run again" on an expired result sends it, not the editor's text as it is now.
  let lastRun = $state.raw<Pending>();
  let queryTag = $state("");
  // Run pressed before the computes were read: the statement as it was then, sent once the compute is known.
  let early = $state.raw<Omit<Pending, "compute">>();
  // The panel shows a query of the history, not a run of this page: only its masked text is known, so its text can
  // be opened but never run again from here.
  let reopened = $state.raw<QueryRecord>();
  let textFailed = $state(false);

  // A new workspace is a new editor: nothing of the last one's run carries over.
  let runWs = "";
  $effect.pre(() => {
    if (ws === runWs) return;
    runWs = ws;
    runToken++;
    runId = undefined;
    lastRun = undefined;
    queryTag = "";
    early = undefined;
    reopened = undefined;
    callError = undefined;
    runNotFound = false;
    submitting = false;
    cancelling = false;
    cancelQueued = undefined;
    cancelSeq++;
  });

  const stmt = createQuery(() => statementQuery(ws, runId));
  const s = $derived(runId !== undefined ? stmt.data : undefined);
  const busy = $derived(submitting || (runId !== undefined && !isTerminal(s?.state)));
  // While a query waits, its compute is read again: it may fail, or wait for something before it can start.
  const waiting = $derived(s?.state === "pending");
  $effect(() => {
    if (!waiting) return;
    const queryKey = keys.usableComputes(ws);
    const timer = setInterval(() => void client.invalidateQueries({ queryKey }), 3000);
    return () => clearInterval(timer);
  });
  // The history knows the end of a query too: the server sends no event for it.
  let told: string | undefined;
  $effect(() => {
    if (runId === undefined || told === runId || !isTerminal(s?.state)) return;
    told = runId;
    const w = ws;
    untrack(() => void client.invalidateQueries({ queryKey: keys.queryAll(w) }));
  });
  // On a phone the line above the result is the result's: "Choose the compute" brings the choice back to it.
  let choosing = $state(false);
  // The run was refused because its compute is stopped, and this person's Start lifts that: the panel offers it.
  const runError = $derived(
    callError instanceof ApiError
      ? callError.body
      : s?.state === "failed" && s.error
        ? failureBody(s.error)
        : undefined,
  );
  // Loaded when a run meets a stopped compute: the page stays inside its size budget (U5).
  const stoppedRunPart = () => import("#lib/computes/StoppedRun.svelte");
  const stopped = $derived(stoppedRun(runError, lastRun?.compute === compute?.name ? compute : null));
  const computeGone = $derived(runNotFound || runError?.class === "KRISHIV_COMPUTE_NOT_FOUND");
  // The listed state may be older than the refusal.
  $effect(() => {
    if (runError?.class === COMPUTE_STOPPED || computeGone)
      void client.invalidateQueries({ queryKey: keys.computeAll(ws) });
  });
  // A compute that stopped has dropped its results.
  const computeStopped = $derived(usable.data?.items.some((c) => c.name === s?.compute && c.state === "stopped"));
  const command = $derived(s?.state === "succeeded" && s.statement_kind === "command");

  // The rows are read while the statement still runs: the engine holds a bounded part of an unread result, so a
  // larger one finishes only as its pages are read.
  const running = $derived(!submitting && s?.state === "running");
  const readable = $derived(
    !submitting && runId !== undefined && s?.statement_kind !== "command" && (running || s?.state === "succeeded"),
  );
  const result = createInfiniteQuery(() => resultQuery(ws, runId ?? "", readable));
  const pages = $derived(result.data?.pages ?? []);
  const held = $derived(heldRows(pages));
  // A page read before the first rows may come without columns.
  const columns = $derived(pages.find((p) => p.columns.length > 0)?.columns ?? []);
  const problem = $derived(readable && result.error ? resultProblem(result.error, running) : undefined);
  const oversized = $derived(pages.some((p) => p.oversized_row));
  // The statement whose whole result can be downloaded: finished, with columns, and still held by its compute. The
  // server refuses a running, cancelled or expired one, and a statement without a result has nothing to write. The
  // link needs the workspace's id, so there is no menu before it is known.
  const downloadId = $derived(
    workspaceId.data !== undefined &&
      readable &&
      !running &&
      columns.length > 0 &&
      problem !== "gone" &&
      problem !== "expired"
      ? runId
      : undefined,
  );

  // The last row the grid shows; the next page is read when it nears the end of the rows read so far.
  let lastVisible = $state(-1);
  const nextRead = $derived(
    !readable || result.isFetching
      ? "none"
      : nextPageRead({
          loaded: held.rows.length,
          lastVisible,
          hasNext: result.hasNextPage,
          problem,
          lastPageRows: pages.at(-1)?.rows.length,
        }),
  );
  $effect(() => {
    if (nextRead === "none") return;
    if (nextRead === "now") {
      untrack(readOn);
      return;
    }
    const timer = setTimeout(readOn, EMPTY_PAGE_PAUSE_MS);
    return () => clearTimeout(timer);
  });

  // The rows ended (the last page, or an answer that the statement is over) before the state was read again: read it
  // now, not at the next poll.
  const over = $derived(
    running && (problem === "ended" || (pages.length > 0 && !result.hasNextPage && !result.isFetching)),
  );
  $effect(() => {
    if (over) untrack(() => void stmt.refetch());
  });

  /** Reads the next page, or the first one when none was read yet. */
  function readOn() {
    void (pages.length > 0 ? result.fetchNextPage() : result.refetch());
  }

  // The progress line counts up while a run is going.
  let now = $state(Date.now());
  $effect(() => {
    if (!busy) return;
    now = Date.now();
    const timer = setInterval(() => (now = Date.now()), 250);
    return () => clearInterval(timer);
  });

  // A failed run marks its line once (the text stays as it was; the focus stays where the person left it).
  let markedFor: string | undefined;
  const engineAt = $derived(s?.state === "failed" ? errorPosition(s, ranText) : null);
  const failedAt = $derived(engineAt ? editorPosition(engineAt, ranFrom, ranText) : null);
  // The position is in the editor's text only while that is the text the run read: not after an edit, another
  // query or a run again (the details stay; the mark and "Go to line" do not).
  const readOnly = $derived(noCompute || locked || fileBlocked);
  const inEditor = $derived(!ranAgain && ranVersion !== undefined && ranVersion === docVersion);
  $effect(() => {
    if (!s || s.state !== "failed" || markedFor === s.id) return;
    markedFor = s.id;
    if (failedAt && untrack(() => inEditor)) editor?.mark(failedAt.line, failedAt.column);
  });

  async function run(again?: Pending) {
    if (!editor) return;
    let p: Pending;
    if (again) {
      if (!compute || !canRun(again.text, compute.name, busy)) return;
      p = { ...again, compute: compute.name, again: true };
    } else {
      if (fileBlocked) return;
      const r = editor.read();
      const { text, selection } = runText(r.doc, r.selection);
      const read = {
        text,
        tag: queryTag,
        from: selection ? { line: r.selectionLine, column: r.selectionColumn } : { line: 0, column: 0 },
        version: docVersion,
        parameters: values?.bound(text),
      };
      if (!noCompute && !busy && lacksValue(text)) return;
      if (!compute) {
        if (!noCompute && canRun(text, "", busy)) early = read;
        return;
      }
      if (!canRun(text, compute.name, busy)) return;
      p = { ...read, compute: compute.name };
    }
    await start(p);
  }

  async function start(p: Pending) {
    const token = ++runToken;
    void save?.flush();
    editor?.mark(null);
    callError = undefined;
    runNotFound = false;
    await submit(p, token);
  }

  // The early run goes once its compute is known; another file or no compute at all drops it.
  $effect(() => {
    if (!early) return;
    if (noCompute || fileBlocked) early = undefined;
    else if (compute) {
      const p = { ...early, compute: compute.name };
      early = undefined;
      untrack(() => void start(p));
    }
  });
  $effect.pre(() => {
    void file;
    early = undefined;
  });

  /** Turns the panel to a statement an earlier page sent. */
  function showLast(id: string, record: QueryRecord) {
    if (submitting || busy) return;
    runToken++;
    view = "rows";
    callError = undefined;
    runNotFound = false;
    lastRun = undefined;
    ranText = "";
    ranFile = DRAFT;
    ranVersion = undefined;
    ranAgain = true;
    lastVisible = -1;
    reopened = record;
    textFailed = false;
    runId = id;
  }

  async function openText(record: QueryRecord) {
    const w = ws;
    const mine = sameSession();
    const { openMasked } = await loadPart(() => import("#lib/queries/again.ts"));
    const move = async () => {
      if (!gone && w === ws) await go(w, DRAFT);
    };
    await openMasked(w, record.statement_text, move, mine);
  }

  async function openReopened(record: QueryRecord) {
    textFailed = false;
    try {
      await openText(record);
    } catch {
      if (reopened === record) textFailed = true;
    }
  }

  async function submit(p: Pending, token: number) {
    submitting = true;
    choosing = false;
    view = "rows";
    reopened = undefined;
    lastVisible = -1;
    lastRun = p;
    ranFrom = p.from;
    ranText = p.text;
    if (!p.again) ranFile = file;
    ranAgain = p.again === true;
    ranVersion = p.again ? undefined : p.version;
    // A cancel of the last statement still on its way says nothing about this one.
    cancelSeq++;
    cancelling = false;
    cancelQueued = undefined;
    try {
      await same();
      if (token !== runToken) return;
      // Cancelled before it was sent: nothing runs.
      if (cancelQueued === token) {
        runId = undefined;
        cancelQueued = undefined;
        cancelling = false;
        return;
      }
      const st = await runStatement(ws, p.text, p.compute, { tag: p.tag, parameters: p.parameters });
      if (token !== runToken) return;
      client.setQueryData(keys.statement(ws, st.id), st);
      runId = st.id;
      void client.invalidateQueries({ queryKey: keys.queryAll(ws) });
      if (cancelQueued === token) {
        cancelQueued = undefined;
        void cancelRun(st.id);
      }
    } catch (e) {
      if (token !== runToken) return;
      runId = undefined;
      callError = e;
      runNotFound = e instanceof ApiError && e.status === 404;
      cancelQueued = undefined;
      cancelling = false;
    } finally {
      if (token === runToken) submitting = false;
    }
  }

  async function cancel() {
    if (cancelling) return;
    // The statement is on its way and has no id yet (`runId` is still the last, finished one): cancel it once the
    // id arrives.
    if (submitting) {
      cancelQueued = runToken;
      cancelling = true;
      return;
    }
    if (runId) await cancelRun(runId);
  }

  async function cancelRun(id: string) {
    const seq = ++cancelSeq;
    cancelling = true;
    try {
      const st = await cancelStatement(ws, id);
      if (id === runId) client.setQueryData(keys.statement(ws, id), st);
    } catch (e) {
      if (id === runId) callError = e;
    } finally {
      if (seq === cancelSeq) cancelling = false;
    }
  }

  const fmtCount = $derived(new Intl.NumberFormat(locale()));
  const time = $derived(s ? durationText(elapsedMs(s, now), locale()) : "");
  // The compute the statement waits for, when it failed: said in place of "Waiting for" or "Starting".
  const waitsOn = $derived(failedCompute(s, usable.data?.items ?? []));
  const doneLine = $derived.by(() => {
    if (!s) return "";
    if (s.state === "cancelled") return q.cancelledRun();
    const rows = rowsLine({
      rowCount: s.row_count,
      held: held.rows.length,
      ended: pages.length > 0 && !result.hasNextPage,
      time,
    });
    return phone.current ? q.onCompute({ result: rows, compute: s.compute }) : rows;
  });
</script>

{#snippet browse()}
  <CatalogTree {ws} onInsert={insert} />
  <!-- Loaded after the tables. When its code does not load, the tables stay as they are. -->
  {#await loadPart(() => import("#lib/sql/SavedQueries.svelte")) then { default: SavedQueries }}
    <SavedQueries {ws} active={file} onleave={() => drawer?.close()} />
  {:catch}{/await}
{/snippet}

{#snippet past()}
  <Lazy load={() => import("#lib/sql/QueryHistory.svelte")}>
    {#snippet children(QueryHistory)}
      <QueryHistory
        {ws}
        {busy}
        turn={() => runToken}
        onshow={(id, record) => {
          drawer?.close();
          showLast(id, record);
        }}
        onopentext={async (record) => {
          await openText(record);
          drawer?.close();
        }}
      />
    {/snippet}
  </Lazy>
{/snippet}

{#snippet saveButton()}
  {#if !fileBlocked && !isSaved}
    <button type="button" class="k-btn" aria-haspopup="dialog" onclick={() => ask("save")}>{q.save()}</button>
  {/if}
{/snippet}

{#snippet schedule()}
  {#if canSchedule && !fileBlocked && !made}
    <button type="button" class="k-btn" aria-haspopup="dialog" onclick={() => ask("schedule")}>
      {#if !phone.current}<Icon name="jobs" small />{/if}{q.schedule()}
    </button>
  {/if}
{/snippet}

{#snippet job(made: Made)}
  <Lazy load={() => import("#lib/sql/ScheduledJob.svelte")}>
    {#snippet children(ScheduledJob)}
      <!-- Each job has its own line: what one says when it is gone is not said of the next. -->
      {#key made.job}<ScheduledJob {ws} {made} ongone={() => forgetJob(person, ws, file, made)} />{/key}
    {/snippet}
  </Lazy>
{/snippet}

{#snippet runButton()}
  {#if noCompute}
    <span class="sqlx-ro">{m.readOnlyNote()}</span>
  {:else if busy}
    <button class="k-btn" onclick={cancel} disabled={cancelling || (!submitting && !runId)}>
      <Icon name="x" small />{cancelling ? m.cancelling() : m.cancel()}
    </button>
  {:else}
    <button
      class="k-btn k-btn--primary"
      onclick={() => void run()}
      disabled={!compute || fileBlocked || blank}
      aria-keyshortcuts="Control+Enter Meta+Enter"
      title={touch() ? undefined : m.runKey()}
    >
      <Icon name="play" small />{hasSelection ? m.runSelection() : m.run()}
    </button>
  {/if}
{/snippet}

{#snippet more()}
  <MoreMenu name={nameOf(file)}>
    {#snippet items(close)}
      {#if !fileBlocked}
        <button
          role="menuitem"
          onclick={() => {
            close();
            share();
          }}
        >
          {m.shareQuery()}
        </button>
        <button
          role="menuitem"
          onclick={() => {
            close();
            tagOpen = true;
          }}
        >
          {m.queryTag()}
        </button>
      {/if}
      {#if phone.current && !noCompute && !fileBlocked}
        <button
          role="menuitem"
          onclick={() => {
            close();
            choosing = true;
          }}
        >
          {q.chooseCompute()}
        </button>
      {/if}
      <button
        role="menuitem"
        onclick={() => {
          close();
          showHistory();
        }}
      >
        {q.history()}
      </button>
    {/snippet}
  </MoreMenu>
{/snippet}

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page k-page--full">
  <div class="sqlx">
    {#if shown}
      {@const label = shown === "tables" ? m.catalogTreeLabel() : q.history()}
      <dialog bind:this={drawer} class="sqlx-drawer" aria-label={label} onclose={() => (shown = undefined)}>
        <header>
          <h2>{label}</h2>
          <button
            type="button"
            class="k-btn k-btn--icon k-btn--ghost"
            aria-label={sectionWords.close()}
            onclick={() => drawer?.close()}
          >
            <Icon name="x" />
          </button>
        </header>
        {#if shown === "tables"}{@render browse()}{:else}{@render past()}{/if}
      </dialog>
    {/if}
    <section class="sqlx-work" aria-label={m.title()}>
      <FileTabs
        {tabs}
        active={file}
        canReopen={closed.some((p) => !tabs.includes(p))}
        {nameOf}
        onOpen={(p) => void go(ws, p)}
        onClose={closeFile}
        onReopen={reopenFile}
        onAlone={() => editor?.focus()}
      />
      <header class="sqlx-h">
        <h1>{nameOf(file)}</h1>
        <span class={["sqlx-saved", locked && made && "sqlx-saved--row"]} role="status" aria-live="polite">
          {#if fileBlocked}
            <!-- Said below, where the result would be. -->
          {:else if locked}
            {q.readOnly()}
            <button class="k-btn k-btn--sm" onclick={() => void copyToEdit()}>{q.copyToEdit()}</button>
            {#if made}{@render job(made)}{/if}
          {:else if saveState === "saving"}
            {m.saving()}
          {:else if saveState === "failed"}
            <span class="bad">{m.saveFailed()}</span>
            <button class="k-btn k-btn--sm" onclick={() => void save?.flush()}>{m.saveAgain()}</button>
          {:else if file === DRAFT ? !made : saveState === "dirty"}
            {q.unsaved()}
          {:else if made}
            {@render job(made)}
          {:else if saveState !== "conflict"}
            {m.savedOk()}
          {/if}
        </span>
        {#if phone.current}
          {@render saveButton()}
          {@render more()}
        {:else}
          <div class="sqlx-bar" role="toolbar" aria-label={m.toolbar()}>
            {#if !noCompute}<ComputePicker {ws} compact />{/if}
            {@render saveButton()}
            {@render schedule()}
            {@render runButton()}
            {@render more()}
          </div>
        {/if}
      </header>
      {#if tagOpen || queryTag}
        <div class="sqlx-tagrow">
          <label for="sqlx-tag">{m.queryTag()}</label>
          <input
            id="sqlx-tag"
            class="k-input"
            bind:value={queryTag}
            maxlength="128"
            aria-describedby="sqlx-tag-h"
            autocomplete="off"
            {@attach (field: HTMLInputElement) =>
              untrack(() => {
                if (tagOpen) field.focus();
              })}
          />
          <span id="sqlx-tag-h" class="muted">{m.queryTagHint()}</span>
        </div>
      {/if}
      {#if values && valued.length > 0}
        {@const open = values}
        <Lazy load={() => import("#lib/sql/QueryValues.svelte")}>
          {#snippet children(QueryValueFields)}<QueryValueFields values={open} shown={valued} />{/snippet}
        </Lazy>
      {/if}
      {#if stuck || saveState === "conflict"}
        <Lazy load={() => import("#lib/sql/SaveProblem.svelte")}>
          {#snippet children(SaveProblem)}
            <SaveProblem
              name={nameOf(file)}
              {stuck}
              conflict={saveState === "conflict"}
              {managed}
              onleave={leave}
              ontheirs={() => void open(ws, file, true).then(() => editor?.focus())}
              oncopy={() => void save?.saveCopy()}
            />
          {/snippet}
        </Lazy>
      {/if}

      <div
        class="sqlx-split"
        id="sqlx-file-panel"
        role={tabs.length > 1 ? "tabpanel" : undefined}
        aria-labelledby={tabs.length > 1 ? `sqlx-ftab-${tabs.indexOf(file)}` : undefined}
      >
        <SqlEditor
          bind:this={editor}
          grow
          initial={waits || unknown ? "" : (drafts[ws] ?? starter())}
          label={m.editorLabel()}
          {readOnly}
          onRun={() => void run()}
          onChange={edited}
          onSelection={(has) => (hasSelection = has)}
        />

        {#if choosing && phone.current && !noCompute}
          <div class="sqlx-strip" {@attach (el: HTMLElement) => el.querySelector("button")?.focus()}>
            {@render runsOn()}
          </div>
        {/if}
        <div class="sqlx-res">
          {#if unknown}
            <ErrorState read error={me.error} onRetry={() => void me.refetch()} />
          {:else if missing}
            {#snippet toNew()}
              <a class="k-btn k-btn--primary" href={resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" })}>
                {m.newQuery()}
              </a>
            {/snippet}
            {@render goneState("query", toNew)}
          {:else if openError}
            <ErrorState read error={openError} onRetry={() => void open(ws, file, true)} />
          {:else if opening}
            <p class="sqlx-ok" role="status" aria-live="polite">{m.opening({ name: nameOf(file) })}</p>
          {:else if noCompute && !reopened}
            {#snippet add()}
              <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved, with a search part -->
              <a class="k-btn k-btn--primary" href={`${resolve("/(app)/w/[ws]/computes", { ws })}?new=1`}>
                {m.newCompute()}
              </a>
            {/snippet}
            {@const mayAdd = caps.data?.create.includes("compute") ?? false}
            <Empty
              title={m.noComputeTitle()}
              body={mayAdd ? m.noComputeAdd() : m.noComputeBody()}
              actions={mayAdd ? add : undefined}
            />
          {:else if stopped && runError}
            {@const compute = stopped}
            {@const failure = runError}
            <Lazy load={stoppedRunPart} loading={Loading}>
              {#snippet children(StoppedRun)}
                <StoppedRun {ws} {compute} {failure} onStarted={() => void run(lastRun)} />
              {/snippet}
            </Lazy>
          {:else if computeGone}
            <p class="sqlx-note" role="alert">{m.computeGone()}</p>
            {#if phone.current && !choosing}<div class="sqlx-strip">{@render runsOn()}</div>{/if}
          {:else if callError}
            <SqlError error={callError} onRetry={reopened ? undefined : run} />
          {:else if early && usable.isError}
            <ErrorState read error={usable.error} onRetry={() => void usable.refetch()} />
          {:else if early}
            <p class="sqlx-ok" role="status">
              <span>{m.earlyBody()}</span>
              <button class="k-btn k-btn--sm" onclick={() => (early = undefined)}>{m.earlyCancel()}</button>
            </p>
          {:else if !runId && !submitting}
            <div class="sqlx-strip">
              {#if phone.current && !choosing}
                {@render runsOn()}
              {:else}
                <span>{q.noResult()}</span>
              {/if}
            </div>
          {:else if busy && (submitting || held.rows.length === 0)}
            {@render progress()}
            {@render noRows()}
          {:else if s?.state === "failed"}
            {@const failed = s}
            <Lazy load={() => import("#lib/sql/Failed.svelte")}>
              {#snippet children(Failed)}
                <Failed
                  s={failed}
                  text={ranText}
                  at={failedAt}
                  {inEditor}
                  canEdit={!readOnly}
                  ongo={(line, column) => editor?.mark(line, column, true)}
                  onfix={(fix) => editor?.correct(ranFrom, fix)}
                />
              {/snippet}
            </Lazy>
            {#if reopened}<div class="sqlx-strip">{@render runAgain()}</div>{/if}
          {:else if s?.state === "cancelled" && held.rows.length === 0}
            {@render goneState("cancelled", reopened ? runAgain : undefined)}
          {:else if s && command}
            {@const cost = costText(s)}
            <div class="sqlx-strip">
              <span role="status">{m.commandDone({ time })}</span>
              {#if cost}<span>{cost}</span>{/if}
            </div>
          {:else if problem === "expired"}
            {#snippet again()}
              {#if reopened}
                {@render runAgain()}
              {:else}
                <button class="k-btn k-btn--primary" onclick={() => void run(lastRun)} disabled={!compute}>
                  {m.runAgain()}
                </button>
              {/if}
            {/snippet}
            {@render goneState("expired", again)}
          {:else if problem && problem !== "wait" && held.rows.length === 0}
            {@render noRows()}
          {:else if s}
            <!-- One block from the first rows to the end of the run: the grid keeps its place and the focus. -->
            {#if busy}
              {@render progress()}
            {:else}
              {@const statement = s}
              <div class="sqlx-strip">
                <span role="status" aria-live="polite">{doneLine}</span>
                {#if reopened && s.state === "cancelled"}{@render runAgain()}{/if}
                {#await loadPart(() => import("#lib/sql/ResultActions.svelte")) then { default: ResultActions }}
                  <ResultActions
                    {ws}
                    workspace={workspaceId.data}
                    {statement}
                    {columns}
                    download={downloadId}
                    file={ranFile === DRAFT ? DRAFT : nameOf(ranFile)}
                    bind:view
                  />
                {:catch}{/await}
              </div>
              {#if s.state === "cancelled" && s.stopped_by_budget}{@render goneState("cancelled")}{/if}
            {/if}
            <ResultViews
              {ws}
              statement={s}
              {view}
              truncated={held.truncated}
              {oversized}
              rows={{ columns, rows: held.rows, more: held.truncated || result.hasNextPage }}
            >
              {#snippet results()}
                {#if held.truncated}
                  <p class="sqlx-note">
                    {m.truncated({ rows: fmtCount.format(HOLD_ROWS) })}
                    {#if busy}
                      {m.truncatedRunning()}
                    {:else if downloadId}
                      {#await loadPart(() => import("#lib/sql/Downloads.svelte")) then { default: Downloads }}
                        <Downloads
                          workspace={workspaceId.data}
                          statement={downloadId}
                          file={ranFile === DRAFT ? DRAFT : nameOf(ranFile)}
                        />
                      {:catch}{/await}
                    {/if}
                  </p>
                {/if}
                {#if oversized}<p class="sqlx-note">{m.oversizedRow()}</p>{/if}
                {#if pages.length > 0}
                  <Lazy load={() => import("#lib/sql/ResultGrid.svelte")}>
                    {#snippet children(ResultGrid)}
                      <ResultGrid
                        {columns}
                        rows={held.rows}
                        rowCount={readable && result.hasNextPage ? (s?.row_count ?? -1) : undefined}
                        label={m.resultRows()}
                        onVisible={(last) => (lastVisible = last)}
                      />
                    {/snippet}
                  </Lazy>
                {/if}
                {#if problem === "gone" || problem === "notShown" || (problem === "failed" && !result.isFetching)}
                  {@render goneState(problem === "gone" ? "next" : "unread", nextRows)}
                {:else if running}
                  <!-- One note that stays while pages come: "loading" would flicker at each read. -->
                  {#if result.hasNextPage && !held.truncated}<p class="sqlx-note">{m.rowsSoFar()}</p>{/if}
                {:else if readable && (result.isFetching || problem === "wait")}
                  <p class="sqlx-note" role="status">{held.rows.length > 0 ? m.loadingMore() : m.loadingRows()}</p>
                {/if}
              {/snippet}
            </ResultViews>
          {/if}
        </div>
      </div>
      {#if phone.current}
        <div class="sqlx-foot" role="toolbar" aria-label={m.toolbar()}>
          <button type="button" class="k-btn" aria-haspopup="dialog" onclick={() => (shown = "tables")}>
            {m.showCatalog()}
          </button>
          {@render schedule()}
          {@render runButton()}
        </div>
      {/if}
    </section>
  </div>
</div>

{#if signedOut}
  <Lazy load={() => import("#lib/sql/SignedOut.svelte")}>
    {#snippet children(SignedOut)}
      <SignedOut
        text={() => drafts[ws] ?? ""}
        onsignin={(warned) => {
          if (warned) warnedOf[ws] = drafts[ws];
          const move = signedOut;
          signedOut = undefined;
          if (move) pass(move);
        }}
        onclose={() => (signedOut = undefined)}
      />
    {/snippet}
  </Lazy>
{/if}

{#if asking?.what === "save"}
  {@const asked = asking}
  <Lazy load={() => import("#lib/sql/SaveQuery.svelte")}>
    {#snippet children(SaveQuery)}
      <SaveQuery
        ws={asked.ws}
        sql={asked.sql}
        title={file === DRAFT ? "" : nameOf(file)}
        like={asked.like}
        onclose={(sending) => cancelled(asked, sending)}
        onsaved={savedAs.bind(undefined, asked)}
      />
    {/snippet}
  </Lazy>
{:else if asking}
  {@const asked = asking}
  <Lazy load={() => import("#lib/sql/ScheduleQuery.svelte")}>
    {#snippet children(ScheduleQuery)}
      <ScheduleQuery
        ws={asked.ws}
        sql={asked.sql}
        name={file === DRAFT ? "" : nameOfTitle(nameOf(file))}
        parameters={asked.parameters}
        onclose={(sending) => cancelled(asked, sending)}
        onscheduled={scheduled.bind(undefined, asked)}
      />
    {/snippet}
  </Lazy>
{/if}

{#snippet runsOn()}
  <span>{q.runsOn()}</span><ComputePicker {ws} compact />
{/snippet}

{#snippet progress()}
  <div class="sqlx-progress">
    <p role="status" aria-live="polite">
      {#if waitsOn}
        <span class={badgeClass(waitsOn.view.tone)}>{waitsOn.view.word}</span>
        <span>{waitsOn.text}</span>
      {:else}
        <span class="k-badge k-badge--info">{m.running()}</span>
        <span>{progressText(s, usable.data?.items ?? [])}</span>
      {/if}
      {#if s}<span class="muted">{m.elapsed({ time })}</span>{/if}
    </p>
    <!-- Outside the status line: the engine's last log lines can be long, and are not read out on every change. -->
    {#if waitsOn?.reason}<p class="sqlx-why">{waitsOn.reason}</p>{/if}
    {#if !waitsOn || waitsOn.view.busy}
      <progress aria-label={waitsOn?.text ?? progressText(s, usable.data?.items ?? [])}></progress>
    {/if}
  </div>
{/snippet}

<FormDialog bind:open={sharing} title={m.shareQuery()} action={m.shareCopy()} onsubmit={() => void copyShared()}>
  <p>{m.shareBody()}</p>
  <textarea class="k-textarea sqlx-share" rows="8" readonly aria-label={m.shareText()} value={shareText}></textarea>
  <p role="status">
    {#if shared === "copied"}{m.shareCopied()}{:else if shared === "failed"}{m.shareCopyFailed()}{/if}
  </p>
</FormDialog>

{#snippet runAgain()}
  {#if reopened}
    {@const record = reopened}
    <button class="k-btn k-btn--sm" onclick={() => void openReopened(record)}>{m.lastText()}</button>
    {#if textFailed}<span role="alert">{m.lastTextFailed()}</span>{/if}
  {:else}
    <button class="k-btn k-btn--sm" onclick={() => void run(lastRun)} disabled={busy || !compute}>
      {m.runAgain()}
    </button>
  {/if}
{/snippet}

{#snippet goneState(what: "query" | "expired" | "rows" | "next" | "unread" | "cancelled", actions?: Snippet)}
  <Lazy load={() => import("#lib/sql/Gone.svelte")}>
    {#snippet children(Gone)}
      <Gone {what} {actions} stoppedByBudget={s?.stopped_by_budget} {computeStopped} />
    {/snippet}
  </Lazy>
{/snippet}

<!-- What to do, or why, when the rows after the shown ones cannot be read. -->
{#snippet nextRows()}
  {#if problem === "gone"}
    {@render runAgain()}
  {:else if problem === "failed"}
    <button class="k-btn k-btn--sm" onclick={readOn}>{m.retry()}</button>
  {:else}
    {result.error instanceof ApiError ? result.error.body?.message : ""}
  {/if}
{/snippet}

<!-- Why no row of the result can be shown, while it runs or after. -->
{#snippet noRows()}
  {#if problem === "gone"}
    {@render goneState("rows", runAgain)}
  {:else if problem === "notShown"}
    <SqlError error={result.error} />
  {:else if problem === "failed"}
    <SqlError error={result.error} onRetry={readOn} />
  {/if}
{/snippet}
