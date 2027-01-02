<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The page of one notebook, `/w/{ws}/notebooks/{file}` (the route makes a new one for another file).
     `{file}` is the catalog file id, so a rename keeps the address. The page asks for an `edit` ticket (or `read`
     when someone else is editing or the person may not write), reads the `.ipynb` from the kernel relay with it
     (never the cookie), and renews the ticket every 45 s. Cells are SQL, Python and Markdown on CodeMirror with
     Jupyter's keys; edits are saved at most every 5 s with the version read as `If-Match`. Each SQL
     cell runs as a statement of its own, on the compute of the picker, and the page stores its result on the relay
     (`#lib/notebooks/sqlstore.ts`). Python cells run on the session's kernel over the relay's socket
     (`#lib/notebooks/pykernel.svelte.ts`). "Versions" (piece 4) lists the kept versions, opens one
     read-only and restores it as a new head, with the head's token as `if_version`. "Git"
     (a notebook in one of the person's working copies) pulls, commits, pushes and settles conflicts. -->
<script lang="ts">
  import "#lib/sql/sql.css";
  import "#lib/notebooks/notebook.css";
  import { onDestroy, tick, untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import ComputePicker from "#lib/computes/ComputePicker.svelte";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import { layout } from "#lib/frame/section-layout.svelte.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import { nameParts } from "#lib/catalog/objects.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import * as sectionWords from "#lib/i18n/gen/sections.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { NotebookSaver, type NotebookSaveState } from "#lib/notebooks/autosave.ts";
  import {
    holderOf,
    openSession,
    readRelayNotebook,
    readSession,
    requestTicket,
    saveRelayNotebook,
    switchCompute,
    BEING_EDITED,
    CELL_RUNNING,
    clearOutputs,
    downloadWithMyOutputs,
    FILE_CHANGED,
    isNamed,
    readVersion,
    restoreVersion,
    TICKET_RENEW_MS,
    VERSION_GONE,
    writeSqlOutput,
    readOutputs,
    SESSION_RESTARTED,
    type FileVersion,
    type Holder,
    type NotebookSession,
    type RelayNotebook,
    type StoredCell,
    type TicketRight,
  } from "#lib/notebooks/calls.ts";
  import { gitPlace } from "#lib/notebooks/git.ts";
  import { GIT_SERVED } from "#lib/notebooks/served.ts";
  import CellEditor from "#lib/notebooks/CellEditor.svelte";
  import KernelBar from "#lib/notebooks/KernelBar.svelte";
  import { pythonLine, sqlLine } from "#lib/notebooks/line.ts";
  import { markdown } from "#lib/notebooks/markdown.ts";
  import Markdown from "#lib/notebooks/Markdown.svelte";
  import { emptyOutput, fileOutputs, sourceHash, type OutputItem } from "#lib/notebooks/outputs.ts";
  import { INTERRUPTED } from "#lib/notebooks/py-error.ts";
  import PyOutput from "#lib/notebooks/PyOutput.svelte";
  import { PythonKernel } from "#lib/notebooks/pykernel.svelte.ts";
  import type Versions from "#lib/notebooks/Versions.svelte";
  import {
    cellChart,
    changeKind,
    codeKindNear,
    commandKey,
    deleteCell,
    insertCell,
    moveCell,
    notebookName,
    readNotebook,
    serializeNotebook,
    withChart,
    type CellChart,
    type CellKind,
    type Notebook,
    type NotebookCell,
  } from "#lib/notebooks/model.ts";
  import { followStatement, runSqlCell, sqlIo, startsSessionState, type SqlRun } from "#lib/notebooks/sqlcell.ts";
  import SqlOutput from "#lib/notebooks/SqlOutput.svelte";
  import {
    isNotKept,
    isSqlCell,
    outputsOf,
    SqlStore,
    storedSql,
    type StoredRun,
    type StoreNote,
  } from "#lib/notebooks/sqlstore.ts";
  import Empty from "#lib/states/Empty.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import { offerOf } from "#lib/requests/offer.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { isNumeric } from "#lib/sql/cells.ts";
  import { cancelStatement } from "#lib/sql/queries.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const props: { ws: string; file: string } = $props();
  // Fixed for this page's life: a save or a release that ends after the person left is still this notebook's.
  const { ws, file } = untrack(() => ({ ws: props.ws, file: props.file }));

  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const noCompute = $derived(usable.isSuccess && !wsDefault.isPending && compute === null);

  // The open notebook.
  let loading = $state(true);
  let openError = $state<unknown>();
  let meta = $state<RelayNotebook>();
  let nb = $state<Notebook>();
  let right = $state<TicketRight>("read");
  let holder = $state<Holder>();
  let saveState = $state<NotebookSaveState>({ kind: "saved" });
  // Counts the reads: a reloaded notebook's cells get new editors even where the ids are the same.
  let loadNo = $state(0);
  let ticket = "";
  let saver: NotebookSaver | undefined;
  let renewTimer: ReturnType<typeof setInterval> | undefined;
  let gone = false;

  // Not while a read is on its way: what is typed then is in no notebook that gets saved.
  const editable = $derived(
    !loading && right === "edit" && nb !== undefined && nb.readOnly === undefined && !stoppedSaving(),
  );
  function stoppedSaving(): boolean {
    return saveState.kind === "taken-over" || saveState.kind === "changed";
  }

  // Cells and selection: command mode when the focus is on a cell, edit mode inside its editor.
  let selected = $state(0);
  let pendingD = false;
  const cellEls: Record<string, HTMLElement> = {};
  const editors: Record<string, CellEditor> = {};
  // The text cell whose text is open in its editor; the others show what they say.
  let editing = $state<string>();
  // Each SQL cell's last run: its number on this page (none for a run another visit started and this page follows),
  // when it began, the source it ran, and what there is to say about its stored result.
  type CellRun = SqlRun & {
    no: number;
    n?: number;
    busy: boolean;
    started?: number;
    source?: string;
    sourceHash?: string;
    /** The statement of a stored run that is followed: known before its first state comes. */
    execution?: string;
    note?: StoreNote | "not-kept";
  };
  let runs = $state<Record<string, CellRun>>({});
  let counter = 0;
  let runNo = 0;
  // SQL cells' results as the relay stored them, for the cells that did not run on this page.
  let sqlStored = $state<Record<string, StoredCell>>({});
  let sqlStore = newSqlStore();

  function newSqlStore(): SqlStore {
    return new SqlStore({
      read: async (cell) => (await readOutputs(file, ticket, cell))[0],
      // A fresh `run` ticket each time, without a kernel: a person who may only read has a result of their own too.
      write: async (cell, output, version) => writeSqlOutput(file, await ticketOf("run"), cell, output, version),
    });
  }

  /** The stored results, at the open and on each reconnect: one still `running` is followed to its end. */
  function onStoredSql(cells: StoredCell[]): void {
    if (gone) return;
    sqlStore.saw(cells);
    const next: Record<string, StoredCell> = {};
    for (const c of cells.filter(isSqlCell)) {
      const r = runs[c.cell_id];
      if (r) {
        // A follow of a stored run that failed (no counter) is tried again; a run of this page stays.
        const retry = r.n === undefined && !r.busy && r.error !== undefined;
        if (!retry || (c.state === "running" && r.note === "not-kept")) continue;
        delete runs[c.cell_id];
      }
      if (c.state === "running") void followStored(c);
      else next[c.cell_id] = c;
    }
    sqlStored = next;
  }

  async function followStored(c: StoredCell): Promise<void> {
    const id = c.cell_id;
    const no = ++runNo;
    const of = { no, sourceHash: c.source_hash, execution: c.execution };
    runs[id] = { ...of, busy: true };
    const stopped = () => runs[id]?.no !== no || gone;
    const r = await followStatement(
      sqlIo(ws),
      c.execution,
      (step) => (runs[id] = { ...step, ...of, busy: true }),
      stopped,
    );
    if (stopped()) return;
    runs[id] = { ...r, ...of, busy: false, note: isNotKept(r.error) ? "not-kept" : undefined };
    await storeEnd(id, no, r, sqlStore.resume(c));
  }

  /** Stores the run's result; a later run of the cell has its own note. */
  async function storeEnd(id: string, no: number, r: SqlRun, to: StoredRun | undefined): Promise<void> {
    const outputs = outputsOf(r);
    if (!outputs || !to) return;
    const note = await to.end(outputs);
    const now = runs[id];
    if (note && now?.no === no) now.note = note;
  }

  // The notebook session (its kernels and their compute); made once a compute is known.
  let session = $state<NotebookSession>();
  let sessionAsked: string | undefined;
  // The session's Python kernel and its socket; made again with each read of the notebook.
  let py = $state<PythonKernel>();
  // What the last Clear outputs or Download left to say (a running cell kept its output, a call failed).
  let outputNote = $state<string>();

  // Outputs the file itself carries: shown only on "Show them", by cell id; the first save by the
  // page writes the head without them.
  let stored = $state<Record<string, OutputItem[]>>();
  let storedError = $state(false);
  let storedSaved = $state(false);
  // The cells' ids at the read: a file given new ids keys its stored outputs by place.
  let loadIds: string[] | undefined;

  async function showStored(): Promise<void> {
    storedError = false;
    try {
      const doc = await readRelayNotebook(file, ticket, true);
      stored = fileOutputs(doc.notebook, loadIds);
    } catch {
      storedError = true;
    }
  }

  // The hash of each cell's source now, for cells whose shown output carries its run's hash.
  let hashes = $state<Record<string, string>>({});
  $effect(() => {
    for (const c of nb?.cells ?? []) {
      const want = py?.outputs[c.id]?.sourceHash ?? runs[c.id]?.sourceHash ?? sqlStored[c.id]?.source_hash;
      if (want === undefined) continue;
      const src = c.source;
      void sourceHash(src).then((h) => {
        if (nb?.cells.find((x) => x.id === c.id)?.source === src && hashes[c.id] !== h) hashes[c.id] = h;
      });
    }
  });

  /** The cell's shown output ran another version of its source: this page's run, or the stored object's hash. */
  function earlier(c: NotebookCell): boolean {
    if (c.kind === "sql") {
      const r = runs[c.id];
      if (r?.source !== undefined) return r.source !== c.source;
      const ranHash = r ? r.sourceHash : sqlStored[c.id]?.source_hash;
      return ranHash !== undefined && hashes[c.id] !== undefined && hashes[c.id] !== ranHash;
    }
    const out = py?.outputs[c.id];
    if (!out || out.items.length === 0) return false;
    const ran = out.execution === undefined ? undefined : py?.ranSource[out.execution];
    if (ran !== undefined) return ran !== c.source;
    return out.sourceHash !== undefined && hashes[c.id] !== undefined && hashes[c.id] !== out.sourceHash;
  }

  const hasOutput = (id: string) =>
    runs[id] !== undefined || sqlStored[id] !== undefined || (py?.outputs[id]?.items.length ?? 0) > 0;

  /**
   * "Clear outputs" of one cell or of all: the relay deletes the caller's stored outputs. A cell that still runs keeps its output and the page says so.
   */
  async function clearOut(cell?: string): Promise<void> {
    if (!nb) return;
    outputNote = undefined;
    const ids = cell === undefined ? nb.cells.map((c) => c.id) : [cell];
    // A write still on its way would store again what is cleared here.
    await sqlStore.settled(ids);
    const running = () => ids.filter((id) => runs[id]?.busy);
    const before = running();
    let refused: string[] = [];
    try {
      refused = await clearOutputs(file, ticket, cell);
    } catch (e) {
      if (isNamed(e, CELL_RUNNING)) outputNote = m.clearRunning();
      else if (e instanceof ApiError && e.status === 503) outputNote = m.clearUnavailable();
      else outputNote = m.clearFailed();
      return;
    }
    // A cell that runs here keeps its output too: the relay cannot refuse a run it has not stored yet.
    refused = [...new Set([...refused, ...before, ...running()])];
    const done = ids.filter((id) => !refused.includes(id));
    py?.cleared(done);
    sqlStore.forget(done);
    for (const id of done) {
      delete sqlStored[id];
      if (runs[id] && !runs[id].busy) delete runs[id];
    }
    if (refused.length > 0) outputNote = m.clearSomeRunning({ count: refused.length });
  }

  /** "Download with my outputs": the relay's `.ipynb` with the caller's own outputs, saved under the file's name. */
  async function downloadMine(): Promise<void> {
    if (!meta) return;
    outputNote = undefined;
    try {
      const blob = await downloadWithMyOutputs(file, ticket);
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = `${notebookName(meta.path)}.ipynb`;
      a.click();
      setTimeout(() => URL.revokeObjectURL(url), 0);
    } catch {
      outputNote = m.downloadFailed();
    }
  }

  // Versions: the list at the right (over the page on a phone), the earlier version open read-only, and what the last
  // restore left to say.
  const phone = new MediaQuery("(max-width: 767px)");
  let versionsOver = $state(false);
  let drawer = $state<HTMLDialogElement>();
  let versionsPanel = $state<Versions>();
  let versionsTimer: ReturnType<typeof setTimeout> | undefined;
  showSection("left", () => (phone.current ? undefined : { label: m.files(), body: others }));
  showSection("right", () => (phone.current || !nb ? undefined : { label: m.versions(), body: past }));
  $effect(() => {
    if (versionsOver) drawer?.showModal();
  });
  $effect(() => {
    if (!phone.current) versionsOver = false;
  });

  function showVersions(): void {
    if (phone.current) versionsOver = true;
    else layout.show("right");
  }

  /** The list a while after a save: not once for each save while the person types. */
  function versionsSoon(): void {
    clearTimeout(versionsTimer);
    versionsTimer = setTimeout(() => versionsPanel?.refresh(true), 5_000);
  }
  let viewing = $state<{ v: FileVersion; nb: Notebook }>();
  let viewNo = 0;
  let restoring = $state(false);
  let versionNote = $state<{ text: string; reload?: boolean }>();

  /** "Nov 27, 2026, 09:12" */
  const versionTime = (iso: string) =>
    new Intl.DateTimeFormat(locale(), {
      dateStyle: "medium",
      timeStyle: "short",
      hourCycle: "h23",
      timeZone: timeZone(),
    }).format(Date.parse(iso));

  async function openVersion(v: FileVersion): Promise<void> {
    versionNote = undefined;
    const no = ++viewNo;
    try {
      const doc = await readVersion(file, ticket, v.version);
      if (no !== viewNo || gone) return;
      viewing = { v, nb: readNotebook(doc.notebook, { bytes: doc.size }) };
      await tick();
      document.getElementById("nb-viewing-h")?.focus();
    } catch (e) {
      if (no !== viewNo) return;
      versionNote = { text: isNamed(e, VERSION_GONE) ? m.versionGone() : m.viewFailed() };
      if (isNamed(e, VERSION_GONE)) versionsPanel?.refresh();
    }
  }

  function backToCurrent(): void {
    viewNo++;
    viewing = undefined;
    versionNote = undefined;
  }

  /**
   * "Restore this version": the page's unsaved edits are written first, then the version becomes a new head over the
   * token the page last read or saved; the page reads the new head. A head that moved meanwhile is "Reload".
   */
  async function restore(): Promise<void> {
    if (!viewing || !meta || !editable || restoring) return;
    const { v } = viewing;
    restoring = true;
    versionNote = undefined;
    try {
      await saver?.flush();
      if (saver?.stopped) return;
      // Not written (the relay is away): a restore would drop these edits, so it waits for them.
      if (saver && saver.state.kind !== "saved") {
        versionNote = { text: m.restoreUnsaved() };
        return;
      }
      const token = saver?.token ?? meta.version_token;
      if (token === undefined) return; // no head to restore over: `editable` hid the button
      await restoreVersion(ws, meta.volume_id, meta.path, v.version, token);
      viewing = undefined;
      await reload();
      versionsPanel?.refresh();
      versionNote = { text: m.restored({ time: versionTime(v.committed_at) }) };
    } catch (e) {
      if (isNamed(e, FILE_CHANGED)) versionNote = { text: m.restoreChanged(), reload: true };
      else if (isNamed(e, VERSION_GONE)) {
        versionNote = { text: m.versionGone() };
        versionsPanel?.refresh();
      } else versionNote = { text: m.restoreFailed() };
    } finally {
      restoring = false;
    }
  }

  // Git: the panel of a notebook that lies in one of the person's working copies.
  let gitOpen = $state(false);
  const place = $derived(GIT_SERVED && meta ? gitPlace(meta.volume, meta.path) : undefined);

  /** Before a Git operation: the page's edits are written, so that the working copy has them. False: they are not. */
  async function flushForGit(): Promise<boolean> {
    await saver?.flush();
    return !saver || saver.state.kind === "saved";
  }

  /**
   * After a Git operation: a file it rewrote is read again, one with edits made meanwhile is left (its next save says
   * that it changed). False when the file is gone, as on a branch without it: the cells stay on the page.
   */
  async function afterGit(): Promise<boolean> {
    if (!meta || gone) return true;
    try {
      const { version_token } = await readRelayNotebook(file, ticket);
      if (version_token === (saver?.token ?? meta.version_token)) return true;
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return false;
    }
    if (!gone && (!saver || saver.state.kind === "saved")) await reload();
    return true;
  }

  async function ticketOf(r: TicketRight): Promise<string> {
    const a = await requestTicket(ws, { file_id: file, right: r });
    // A 202 answers only a take over, which this piece does not ask for.
    if (a.kind !== "ticket") throw new ApiError(409, undefined);
    return a.ticket.ticket;
  }

  async function write(text: string, token: string): Promise<string> {
    const put = (): Promise<string> => saveRelayNotebook(file, ticket, text, token);
    return put().catch(async (e: unknown) => {
      if (!isNamed(e, BEING_EDITED)) throw e;
      // The hold was released, by another client of this person. Once: refused again, or the ticket refused because
      // someone else edits, and the page turns read-only. What they saved meanwhile is kept either way: the write
      // names the version it read.
      ticket = await ticketOf("edit");
      return put();
    });
  }

  async function open(): Promise<void> {
    loading = true;
    openError = undefined;
    holder = undefined;
    // A renewal of the read before would take editing again, also when this one fails.
    clearInterval(renewTimer);
    try {
      // Read first, edit asked for after: a notebook that does not open is then never held against other people.
      ticket = await ticketOf("read");
      let doc = await readRelayNotebook(file, ticket);
      // Left meanwhile: editing is not asked for.
      if (gone) return;
      // Nothing can be saved, so the page does not hold editing against other people.
      let r: TicketRight = "read";
      if (!doc.saving_unavailable) {
        try {
          ticket = await ticketOf("edit");
          r = "edit";
        } catch (e) {
          holder = holderOf(e);
          // Someone else edits, or the person may only read: the page stays read-only.
          if (holder === undefined && !(e instanceof ApiError && e.status === 403)) throw e;
        }
        // Another editor may have saved and left since the first read: what is edited is read while editing is held.
        if (r === "edit" && !gone) doc = await readRelayNotebook(file, ticket);
      }
      if (gone) return;
      right = r;
      meta = doc;
      py?.dispose();
      py = new PythonKernel({ ws, file, pageTicket: () => ticket, onSql: onStoredSql });
      runs = {};
      sqlStored = {};
      sqlStore = newSqlStore();
      const storedRead = py.showStored();
      void refreshSession();
      loadNo++;
      nb = readNotebook(doc.notebook, {
        bytes: doc.size,
        storedOutputs: doc.stored_outputs,
        readOnly: r === "read" || doc.read_only === true,
      });
      if (doc.saving_unavailable) nb.readOnly ??= "no-saving";
      // The relay refuses saves of a format newer than it writes, also where the page could read it.
      if (doc.read_only && !doc.saving_unavailable) nb.readOnly ??= "newer-format";
      loadIds = nb.idsAssigned ? nb.cells.map((c) => c.id) : undefined;
      stored = undefined;
      storedError = false;
      storedSaved = false;
      hashes = {};
      selected = 0;
      editing = undefined;
      picks = {};
      said = "";
      saveState = { kind: "saved" };
      saver?.dispose();
      saver =
        r === "edit" && nb.readOnly === undefined && doc.version_token !== undefined
          ? new NotebookSaver({
              write: async (text, token) => {
                const t = await write(text, token);
                storedSaved = true;
                return t;
              },
              onState: (s) => {
                saveState = s;
                if (s.kind === "saved") versionsSoon();
              },
              text: serializeNotebook(nb),
              token: doc.version_token,
            })
          : undefined;
      startRenewal(r);
      if (loadNo === 1) void storedRead.then(toFailed);
    } catch (e) {
      openError = e;
    } finally {
      loading = false;
    }
  }

  /** The person has begun to use the page: it no longer moves by itself. */
  let begun = false;

  /** On a phone the notebook opens at the first cell whose last run failed. */
  async function toFailed(): Promise<void> {
    if (!phone.current || gone || begun) return;
    await tick();
    const i = (nb?.cells ?? []).findIndex((c) => {
      const kept = sqlStored[c.id];
      if (c.kind === "sql") return kept !== undefined && storedSql(kept).error !== undefined;
      return py?.outputs[c.id]?.items.some((o) => o.type === "error" && o.ename !== INTERRUPTED) ?? false;
    });
    const id = nb?.cells[i]?.id;
    if (id === undefined) return;
    selected = i;
    const cell = cellEls[id];
    if (cell) keepInSight(cell);
  }

  /**
   * Scrolls to a cell, or to its error where both do not fit. The editors and the error's words get their height
   * after this, so it is done again with each change for a few seconds, until the person begins.
   */
  function keepInSight(cell: HTMLElement): void {
    const until = performance.now() + 5_000;
    const sizes = new ResizeObserver(() => {
      if (gone || begun || performance.now() > until) return sizes.disconnect();
      cell.scrollIntoView({ block: "start" });
      const error = cell.querySelector(".k-error");
      const end = document.querySelector(".actions--bar")?.getBoundingClientRect().top ?? innerHeight;
      if (error && error.getBoundingClientRect().bottom > end) error.scrollIntoView({ block: "center" });
    });
    sizes.observe(cell.parentElement ?? cell);
  }

  /** After a reload: the session as it is now, so a kernel started since it was made is attached to. */
  async function refreshSession(): Promise<void> {
    const id = session?.id;
    if (id === undefined) return;
    try {
      const s = await readSession(ws, id);
      if (!gone && !moving && session?.id === id) session = s;
    } catch (e) {
      if (isNamed(e, SESSION_RESTARTED)) await renewSession(id);
      // Else the session as known stands; a run attaches to the kernel or starts one.
    }
  }

  /** The server ended the session (its compute restarted): the page opens a new one, whose kernel starts at a run. */
  async function renewSession(old: string): Promise<void> {
    const c = compute?.name ?? session?.compute ?? undefined;
    try {
      const s = await openSession(ws, file, c);
      if (!gone && session?.id === old) session = s;
    } catch {
      if (session?.id === old) {
        session = undefined;
        sessionAsked = undefined;
      }
    }
  }

  function startRenewal(r: TicketRight): void {
    clearInterval(renewTimer);
    renewTimer = setInterval(() => {
      void ticketOf(r).then(
        (t) => (ticket = t),
        (e) => {
          // Editing was taken over: the page turns read-only and says who (the saver stops at its next save too).
          const h = holderOf(e);
          if (h !== undefined && saveState.kind !== "taken-over") {
            saver?.dispose();
            saveState = { kind: "taken-over", holder: h };
            right = "read";
            void ticketOf("read").then(
              (t) => (ticket = t),
              () => {},
            );
            startRenewal("read");
          }
        },
      );
    }, TICKET_RENEW_MS);
  }

  untrack(() => void open());

  // A move of the session to the picked compute that was refused: it stays where it was, and the page says so.
  let moving = $state(false);
  let moveFailed = $state<{ from: string; to: string }>();

  /** Moves the session to the picker's compute, and on to a later pick made meanwhile. */
  async function followPicker(): Promise<void> {
    if (moving) return;
    moving = true;
    moveFailed = undefined;
    try {
      while (!gone && session && compute && session.compute !== compute.name) {
        const to = compute.name;
        try {
          session = await switchCompute(ws, session.id, to);
        } catch (e) {
          if (isNamed(e, SESSION_RESTARTED)) {
            await renewSession(session.id);
            continue;
          }
          if (compute?.name !== to) continue;
          moveFailed = { from: session.compute ?? "", to };
          return;
        }
      }
    } finally {
      moving = false;
    }
  }

  // The session follows the picker: made with its compute, moved when the person picks another one.
  $effect(() => {
    const c = compute?.name;
    const id = meta?.file_id;
    if (!c || !id) return;
    untrack(() => {
      if (session) void followPicker();
      else if (!session && sessionAsked !== id) {
        sessionAsked = id;
        void openSession(ws, id, c).then(
          (s) => {
            session = s;
            // Another compute may have been picked while the session was made.
            void followPicker();
          },
          () => (sessionAsked = undefined),
        );
      }
    });
  });

  $effect(() => {
    const k = py;
    const s = session;
    untrack(() => k?.setSession(s));
  });

  function changed(): void {
    if (nb && saver && editable) saver.change(serializeNotebook(nb));
  }

  function setCells(cells: NotebookCell[]): void {
    if (!nb) return;
    nb.cells = cells;
    changed();
  }

  function onCellText(id: string, text: string): void {
    const c = nb?.cells.find((x) => x.id === id);
    if (!c) return;
    c.source = text;
    changed();
  }

  async function focusCell(i: number, edit = false): Promise<void> {
    if (!nb || nb.cells.length === 0) return;
    selected = Math.max(0, Math.min(i, nb.cells.length - 1));
    await tick();
    const c = nb.cells[selected];
    if (!c) return;
    if (!edit || !editable) {
      cellEls[c.id]?.focus();
      return;
    }
    if (isText(c)) {
      editing = c.id;
      await tick();
    }
    editors[c.id]?.focus();
  }

  function add(kind: CellKind, where: "above" | "below" = "below", at = selected): void {
    if (!nb || !editable) return;
    const r = insertCell(nb.cells, nb.cells.length === 0 ? -1 : at, where, kind);
    setCells(r.cells);
    void focusCell(r.index, true);
  }

  /** Runs one cell and answers at its end whether it went well; a cell with nothing to run does. */
  async function execute(c: NotebookCell): Promise<boolean> {
    if ((c.kind !== "sql" && c.kind !== "python") || c.raw || c.source.trim() === "") return true;
    if (moving) return false;
    said = "";
    if (c.kind === "python") {
      const ok = session ? ((await py?.run(c.id, c.source)) ?? false) : false;
      if (!gone && py?.runs[c.id]) tell(c);
      return ok;
    }
    // The session's compute, so SQL and Python cells run on one (a refused move keeps the old one); SQL needs no
    // session: it runs where kernels are off too.
    const on = session?.compute ?? compute?.name;
    if (on === undefined) return false;
    const n = ++counter;
    const no = ++runNo;
    const id = c.id;
    const source = c.source;
    const of = { no, n, source, started: Date.now() };
    delete sqlStored[id];
    runs[id] = { ...of, busy: true };
    const stopped = () => runs[id]?.no !== no || gone;
    const store = sqlStore;
    let to: Promise<StoredRun> | undefined;
    const r = await runSqlCell(
      sqlIo(ws),
      { text: source, compute: on },
      (step) => {
        runs[id] = { ...step, ...of, busy: true };
        const execution = step.statement?.id;
        if (execution !== undefined && stopWhenKnown.delete(no)) void cancel(execution);
        if (execution !== undefined) to ??= sourceHash(source).then((h) => store.begin(id, execution, h));
      },
      stopped,
    );
    if (stopped()) return false;
    runs[id] = { ...r, ...of, busy: false };
    stopWhenKnown.delete(no);
    tell(c);
    void to?.then((t) => storeEnd(id, no, r, t));
    return r.statement?.state === "succeeded";
  }

  async function runCell(i: number, advance: boolean): Promise<void> {
    const c = nb?.cells[i];
    if (!c) return;
    const wasText = editing === c.id;
    if (wasText) editing = undefined;
    void execute(c);
    if (advance) {
      if (i === (nb?.cells.length ?? 0) - 1 && editable) add(c.kind === "markdown" ? "sql" : c.kind, "below", i);
      else await focusCell(i + 1);
    } else if (wasText) await focusCell(i);
  }

  let runningAll = $state(false);

  /** "Run all": each cell after the one above it ended, to the first that fails (Jupyter's order). */
  async function runAll(): Promise<void> {
    if (!nb || runningAll) return;
    runningAll = true;
    stopRunAll = false;
    const load = loadNo;
    try {
      for (const id of nb.cells.map((c) => c.id)) {
        if (gone || stopRunAll || load !== loadNo) return;
        // Read now: the person may have changed or deleted the cell while those above it ran.
        const c = nb?.cells.find((x) => x.id === id);
        if (c && !(await execute(c))) return;
      }
    } finally {
      runningAll = false;
    }
  }

  let stopRunAll = false;
  /** Runs stopped before the server gave them an id, by their number. */
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- not shown on the page
  const stopWhenKnown = new Set<number>();
  // How the last run ended, for a screen reader.
  let said = $state("");

  /** Something runs or waits to: "Run all" is "Stop". */
  const working = $derived(
    runningAll ||
      Object.values(runs).some((r) => r.busy) ||
      Object.values(py?.runs ?? {}).some((r) => r.state === "waiting" || r.state === "running") ||
      (py !== undefined && py.ready && py.busy),
  );
  let now = $state(Date.now());
  $effect(() => {
    if (!working) return;
    now = Date.now();
    const clock = setInterval(() => (now = Date.now()), 1_000);
    return () => clearInterval(clock);
  });

  async function cancel(statement: string): Promise<void> {
    try {
      await cancelStatement(ws, statement);
    } catch (e) {
      // 409: it ended meanwhile.
      if (!(e instanceof ApiError && e.status === 409)) outputNote = m.stopSome();
    }
  }

  /** "Stop": every cell that runs or waits. */
  function stopAll(): void {
    outputNote = undefined;
    stopRunAll = true;
    for (const r of Object.values(runs)) {
      if (!r.busy) continue;
      const execution = r.statement?.id ?? r.execution;
      if (execution !== undefined) void cancel(execution);
      else stopWhenKnown.add(r.no);
    }
    py?.stopRuns();
  }

  /** The small line under a cell: its kind and how its last run went. */
  function lineOf(c: NotebookCell): string {
    if (c.raw || c.kind === "markdown") return kindName(c);
    if (c.kind === "sql") {
      const kept = sqlStored[c.id];
      return sqlLine(runs[c.id], kept && storedSql(kept), now, locale());
    }
    const errors = py?.outputs[c.id]?.items.filter((i) => i.type === "error") ?? [];
    const ended = errors.some((i) => i.ename === INTERRUPTED) ? "stopped" : errors.length > 0 ? "failed" : undefined;
    return pythonLine(py?.runs[c.id], ended, now, locale());
  }

  function tell(c: NotebookCell): void {
    const i = nb?.cells.findIndex((x) => x.id === c.id) ?? -1;
    if (i >= 0) said = m.cellLabel({ n: i + 1, kind: lineOf(c) });
  }

  // Charts chosen in a notebook that this person cannot change: on this page only.
  let picks = $state<Record<string, CellChart | undefined>>({});
  const chartOf = (c: NotebookCell) => (c.id in picks ? picks[c.id] : cellChart(c.metadata));

  /** The cell shows rows with a number to draw against another column. */
  function canChart(c: NotebookCell): boolean {
    const r = runs[c.id];
    const kept = sqlStored[c.id];
    const table = r || !kept ? undefined : storedSql(kept).table;
    const types = r ? (r.page?.columns.map((x) => x.type) ?? []) : (table?.types ?? []);
    const rows = r ? (r.page?.rows.length ?? 0) : (table?.rows.length ?? 0);
    return c.kind === "sql" && rows > 0 && types.length > 1 && types.some(isNumeric);
  }

  function setChart(id: string, chart: CellChart | undefined): void {
    const c = nb?.cells.find((x) => x.id === id);
    if (!c) return;
    if (!editable) {
      picks[id] = chart;
      return;
    }
    c.metadata = withChart(c.metadata, chart);
    changed();
  }

  const isText = (c: NotebookCell) => c.kind === "markdown" && !c.raw;
  const isCode = (c: NotebookCell) => c.kind !== "markdown" && !c.raw;

  /** The focus went from a text cell to another place of the page: it shows what it says again. */
  function onCellLeft(e: FocusEvent & { currentTarget: HTMLElement }, c: NotebookCell): void {
    if (editing !== c.id || !document.hasFocus()) return;
    if (!(e.relatedTarget instanceof Node && e.currentTarget.contains(e.relatedTarget))) editing = undefined;
  }

  let kernelBar = $state<KernelBar>();
  const kernelHere = $derived(py?.kernel !== undefined && py.kernel.state !== "stopped");

  const list = resolve("/(app)/w/[ws]/sql/[...file]", { ws, file: "" });
  /** The folder of the notebook's file, on the Files page. */
  const folder = $derived(
    meta &&
      resolve("/(app)/w/[ws]/files/[...volume]", {
        ws,
        volume: nameParts(meta.volume).map(encodeURIComponent).join("/"),
      }) +
        (meta.path.includes("/")
          ? `?prefix=${encodeURIComponent(meta.path.slice(0, meta.path.lastIndexOf("/") + 1))}`
          : ""),
  );

  function onCellKey(e: KeyboardEvent, i: number): void {
    // Only command mode: keys typed inside the editor are its own.
    if (e.target !== e.currentTarget) return;
    const a = commandKey(e, pendingD);
    pendingD = a?.kind === "arm-delete";
    if (!a || !nb) return;
    if (!editable && (a.kind === "insert" || a.kind === "change" || a.kind === "delete" || a.kind === "arm-delete"))
      return;
    e.preventDefault();
    switch (a.kind) {
      case "edit":
        void focusCell(i, true);
        break;
      case "select":
        void focusCell(i + a.by);
        break;
      case "insert":
        add(codeKindNear(nb.cells, i + (a.where === "below" ? 1 : 0)), a.where, i);
        break;
      case "change":
        setCells(changeKind(nb.cells, i, a.to === "markdown" ? "markdown" : codeKindNear(nb.cells, i)));
        break;
      case "delete": {
        const r = deleteCell(nb.cells, i);
        setCells(r.cells);
        void focusCell(r.index);
        break;
      }
      case "run":
        void runCell(i, a.advance);
        break;
      default:
        // "arm-delete": the next D deletes.
        break;
    }
  }

  function move(i: number, by: -1 | 1): void {
    if (!nb) return;
    const r = moveCell(nb.cells, i, by);
    setCells(r.cells);
    void focusCell(r.index);
  }

  function remove(i: number): void {
    if (!nb) return;
    const r = deleteCell(nb.cells, i);
    setCells(r.cells);
    void focusCell(r.index);
  }

  async function reload(): Promise<void> {
    viewNo++;
    viewing = undefined;
    versionNote = undefined;
    saver?.dispose();
    saver = undefined;
    await open();
  }

  function leave(): void {
    if (gone) return;
    gone = true;
    clearInterval(renewTimer);
    clearTimeout(versionsTimer);
    py?.dispose();
    const s = saver;
    // What the one before typed is not written in the next person's name.
    if (leavesSession(null)) return s?.dispose();
    // Editing is not given back: the person's tabs and devices share the one hold, and a release from here would end
    // the save of another of them. Nothing renews it from now on, so it lapses.
    void (s ? s.flush() : Promise.resolve()).finally(() => s?.dispose());
  }
  onDestroy(() => leave());

  /** Closing the tab with edits not written yet: the browser asks first, and the save starts meanwhile. */
  function beforeUnload(e: BeforeUnloadEvent): void {
    if (!saver || saver.stopped || saver.state.kind === "saved" || leavesSession(null)) return;
    e.preventDefault();
    void saver.flush();
  }

  /** The browser kept the page and shows it again ("Back"): it opens anew, since leaving ended its work. */
  function shownAgain(e: PageTransitionEvent): void {
    if (!e.persisted || !gone) return;
    gone = false;
    void reload();
  }

  const kindName = (c: NotebookCell) =>
    c.raw ? m.kindRaw() : c.kind === "sql" ? m.kindSql() : c.kind === "python" ? m.kindPython() : m.kindMarkdown();

  /** A cell that can run now: SQL needs a compute, Python the notebook session. */
  const canRun = (c: NotebookCell) => !moving && (session !== undefined || (c.kind === "sql" && !!compute));

  const readOnlyNote = $derived.by(() => {
    if (!nb) return undefined;
    if (nb.readOnly === "too-large") return m.readOnlyLarge();
    if (nb.readOnly === "newer-format") return m.readOnlyNewer();
    if (nb.readOnly === "no-saving") return m.readOnlyNoSaving();
    if (nb.readOnly === "not-notebook") return m.readOnlyNotNotebook();
    if (saveState.kind === "taken-over")
      return saveState.holder ? m.takenOver({ name: saveState.holder.name }) : m.takenOverNoName();
    if (holder) return m.beingEdited({ name: holder.name });
    if (right === "read") return m.readOnlyRights();
    return undefined;
  });
  const offer = $derived(offerOf(openError));
  const notFound = $derived(openError instanceof ApiError && openError.status === 404);
  const title = $derived(meta ? notebookName(meta.path) : m.title());
</script>

<svelte:window
  onbeforeunload={beforeUnload}
  onpagehide={leave}
  onpageshow={shownAgain}
  onpointerdown={() => (begun = true)}
  onkeydown={() => (begun = true)}
  onwheel={() => (begun = true)}
/>
<svelte:head>
  <title>{title} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>

{#snippet item(label: string, close: () => void, act: () => void, disabled = false, danger = false)}
  <button
    type="button"
    role="menuitem"
    class={[danger && "danger"]}
    {disabled}
    onclick={() => {
      close();
      act();
    }}
  >
    {label}
  </button>
{/snippet}

{#snippet text(c: NotebookCell)}
  <div class="nb-t">
    {#if c.source.trim() === ""}
      <p class="nb-quiet">{m.noText()}</p>
    {:else}
      <Markdown blocks={markdown(c.source)} under={1} />
    {/if}
  </div>
{/snippet}

{#snippet others()}
  <Lazy load={() => import("#lib/sql/SavedQueries.svelte")} loading={Loading}>
    {#snippet children(SavedQueries)}
      <SavedQueries {ws} active="" openFile={file} openName={meta && notebookName(meta.path)} bare />
    {/snippet}
  </Lazy>
{/snippet}

{#snippet past()}
  {#if meta}
    {@const { volume_id: volume, path } = meta}
    <Lazy load={() => import("#lib/notebooks/Versions.svelte")} loading={Loading}>
      {#snippet children(Part)}
        <Part
          bind:this={versionsPanel}
          {ws}
          vol={volume}
          {path}
          open={viewing?.v.version}
          onOpen={(v) => {
            drawer?.close();
            if (v) void openVersion(v);
            else backToCurrent();
          }}
        />
      {/snippet}
    </Lazy>
  {/if}
{/snippet}

<div class="k-page nb-page">
  {#if loading && !nb}
    <h1 class="sr-only">{m.loading()}</h1>
    <Loading lines={6} />
  {:else if offer}
    <Refused {ws} {offer} />
  {:else if notFound}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="search" heading={1}>
      {#snippet actions()}<a class="k-btn" href={resolve("/")}>{frame.home()}</a>{/snippet}
    </Empty>
  {:else if openError !== undefined}
    <h1 class="sr-only">{m.title()}</h1>
    <ErrorState read title={m.openFailed()} error={openError} onRetry={() => void open()} />
  {:else if nb && meta}
    {#snippet lead()}
      <span class="nb-lead">
        <span role="status">
          {#if editable || saveState.kind !== "saved"}
            {#if saveState.kind === "saved"}
              {m.saved()}
            {:else if saveState.kind === "saving"}
              {m.saving()}
            {:else if saveState.kind === "dirty"}
              {m.notSavedYet()}
            {:else if saveState.kind === "retrying"}
              {saveState.error instanceof ApiError && saveState.error.code === "quota_exceeded"
                ? saveState.error.message
                : m.retrying()}
            {/if}
          {/if}
        </span>
        {#if noCompute}
          <span>{m.noCompute()}</span>
        {:else}
          <span class="nb-on">
            {#if compute}{working ? m.runningOn() : m.runsOn()}{/if}
            <ComputePicker {ws} compact />
          </span>
        {/if}
      </span>
    {/snippet}
    {#snippet actions()}
      {#if !viewing && (working || !noCompute)}
        <!-- One button, so that the focus stays on it. The second click of a double click does not stop the run. -->
        <button
          type="button"
          class={["k-btn", !working && "k-btn--primary"]}
          disabled={!working && (moving || !nb?.cells.some((c) => isCode(c) && canRun(c)))}
          onclick={(e) => {
            if (e.detail > 1) return;
            if (working) stopAll();
            else void runAll();
          }}
        >
          <Icon name={working ? "x" : "play"} small />{working ? m.stop() : m.runAll()}
        </button>
      {/if}
      <MoreMenu name={title}>
        {#snippet items(close)}
          {#if !viewing}
            {@render item(m.clearAll(), close, () => void clearOut())}
            {@render item(m.downloadMine(), close, () => void downloadMine())}
          {/if}
          {@render item(m.versions(), close, showVersions)}
          <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- `folder` is resolved above -->
          {#if folder}<a role="menuitem" href={folder} onclick={close}>{m.openFolder()}</a>{/if}
          {#if !viewing}
            {#if place}{@render item(m.git(), close, () => (gitOpen = true))}{/if}
            <!-- A kernel that was running before this page opened may not have said yet whether it is at work. -->
            {#if py?.interruptible && !working}{@render item(m.stopPythonCell(), close, () => py?.interrupt())}{/if}
            {#if py?.ready}{@render item(m.restartKernel(), close, () => void py?.restart())}{/if}
            {#if kernelHere}{@render item(m.stopKernel(), close, () => kernelBar?.stop())}{/if}
          {/if}
        {/snippet}
      </MoreMenu>
    {/snippet}
    <PageHead {title} back={{ href: list, label: m.files() }} {lead} help={m.keysHint()} {actions} bar />
    <p class="sr-only" role="status">{said}</p>

    {#if saveState.kind === "changed"}
      <div class="nb-note nb-note--warn" role="alert">
        <Icon name="warn" />
        <div>
          <strong>{m.changedTitle()}</strong>
          <p>{m.changedBody()}</p>
          <p><button type="button" class="k-btn k-btn--sm" onclick={() => void reload()}>{m.reload()}</button></p>
        </div>
      </div>
    {:else if readOnlyNote}
      <p class="nb-note" role="note">{readOnlyNote}</p>
    {/if}
    {#if nb.storedOutputs}
      <div class="nb-note" role="note">
        <p>
          {storedSaved ? m.storedKept() : m.storedOutputs()}
          {#if stored === undefined}
            <button type="button" class="k-btn k-btn--sm" onclick={() => void showStored()}>{m.showStored()}</button>
          {:else}
            <button type="button" class="k-btn k-btn--sm" onclick={() => (stored = undefined)}>
              {m.hideStored()}
            </button>
          {/if}
        </p>
        <p class="nb-quiet">{m.storedWarning()}</p>
        {#if storedError}<p role="alert">{m.storedFailed()}</p>{/if}
      </div>
    {/if}
    {#if nb.idsAssigned && !editable}
      <p class="nb-note" role="note">{m.idsNote()}</p>
    {/if}

    {#if gitOpen && place}
      {@const { folder, inRepo } = place}
      <Lazy load={() => import("#lib/notebooks/GitPanel.svelte")} loading={Loading}>
        {#snippet children(GitPanel)}
          <GitPanel
            {ws}
            {folder}
            {inRepo}
            beforeRun={flushForGit}
            onChanged={afterGit}
            alive={() => !gone}
            onClose={() => (gitOpen = false)}
          />
        {/snippet}
      </Lazy>
    {/if}
    {#if versionNote}
      <p class="nb-note" role="status">
        {versionNote.text}
        {#if versionNote.reload}
          <button type="button" class="k-btn k-btn--sm" onclick={() => void reload()}>{m.reload()}</button>
        {/if}
      </p>
    {/if}

    {#if viewing}
      {@const v = viewing.v}
      <div class="nb-viewing" role="region" aria-labelledby="nb-viewing-h">
        <h2 id="nb-viewing-h" tabindex="-1">
          {m.viewingTitle({
            time: versionTime(v.committed_at),
            name: v.written_by?.name ?? (v.kind === "outside" ? m.outsideWriter() : m.unknownWriter()),
          })}
        </h2>
        <p>{m.viewingNote()}</p>
        <p class="nb-viewing-acts">
          {#if editable}
            <button
              type="button"
              class="k-btn k-btn--primary k-btn--sm"
              disabled={restoring}
              onclick={() => void restore()}
            >
              {m.restore()}
            </button>
          {/if}
          <button type="button" class="k-btn k-btn--sm" onclick={backToCurrent}>{m.backToCurrent()}</button>
        </p>
      </div>
      <ol class="nb-cells" aria-label={m.cells()}>
        {#each viewing.nb.cells as c, i (`${v.version}:${c.id}`)}
          <li
            class={["nb-cell", isText(c) && "nb-cell--text"]}
            aria-label={m.cellLabel({ n: i + 1, kind: kindName(c) })}
          >
            {#if isText(c)}
              {@render text(c)}
            {:else}
              <CellEditor initial={c.source} kind={c.kind} label={m.editorLabel({ n: i + 1 })} readOnly />
              <div class="nb-k"><span>{kindName(c)}</span></div>
            {/if}
          </li>
        {/each}
      </ol>
    {:else}
      {#if py && !noCompute && (py.kernel || nb.cells.some((c) => c.kind === "python"))}
        <KernelBar bind:this={kernelBar} kernel={py} />
      {/if}
      {#if moveFailed}
        <p class="nb-note nb-note--warn" role="alert">
          <Icon name="warn" /><span>
            {m.moveFailed(moveFailed)}
            <button type="button" class="k-btn k-btn--sm" onclick={() => void followPicker()}>{m.tryAgain()}</button>
          </span>
        </p>
      {/if}
      {#if outputNote}
        <p class="nb-note" role="status">{outputNote}</p>
      {/if}
      {#if py?.stopsLater}
        <p class="nb-note" role="status">{m.stopsLater()}</p>
      {/if}

      {#if nb.cells.length === 0}
        <Empty title={m.empty()} body={editable ? m.emptyBody() : ""} icon="plus">
          {#snippet actions()}
            {#if editable}
              <button type="button" class="k-btn k-btn--primary" onclick={() => add("sql")}>{m.emptyAdd()}</button>
            {/if}
          {/snippet}
        </Empty>
      {:else}
        <ol class="nb-cells" aria-label={m.cells()}>
          {#each nb.cells as c, i (`${loadNo}:${c.id}`)}
            {@const r = runs[c.id]}
            {@const run = c.kind === "python" ? py?.runs[c.id] : undefined}
            {@const query = c.kind === "sql" ? r?.statement?.query_id : undefined}
            {@const shown = isText(c) && editing !== c.id}
            <!-- Jupyter's command mode: the cell itself takes the focus and the keys (A, B, M, Y, D D, Enter). -->
            <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
            <li
              class={["nb-cell", isText(c) && "nb-cell--text", i === selected && "is-selected"]}
              tabindex="0"
              aria-label={m.cellLabel({ n: i + 1, kind: kindName(c) })}
              aria-current={i === selected ? "true" : undefined}
              bind:this={cellEls[c.id]}
              onkeydown={(e) => onCellKey(e, i)}
              onfocus={() => (selected = i)}
              onfocusout={(e) => onCellLeft(e, c)}
              ondblclick={(e) => {
                const onControl = e.target instanceof Element && e.target.closest("a, button") !== null;
                if (shown && editable && !onControl) void focusCell(i, true);
              }}
            >
              {#if isCode(c)}
                <button
                  type="button"
                  class="k-btn k-btn--icon k-btn--ghost nb-run"
                  aria-label={m.runCell()}
                  title={m.runCell()}
                  disabled={!canRun(c) || r?.busy || run?.state === "waiting" || run?.state === "running"}
                  onclick={() => void runCell(i, false)}
                >
                  <Icon name="play" />
                </button>
              {/if}
              {#if shown}
                {@render text(c)}
              {:else}
                <CellEditor
                  bind:this={editors[c.id]}
                  initial={c.source}
                  kind={c.kind}
                  label={m.editorLabel({ n: i + 1 })}
                  readOnly={!editable || c.raw === true}
                  onChange={(t) => onCellText(c.id, t)}
                  onRun={(advance) => void runCell(i, advance)}
                  onEscape={() => {
                    editing = undefined;
                    void focusCell(i);
                  }}
                  onFocus={() => (selected = i)}
                />
              {/if}
              <div class="nb-k">
                {#if !isText(c)}<span>{lineOf(c)}</span>{/if}
                {#if editable || hasOutput(c.id) || query}
                  <span class="nb-more">
                    <MoreMenu name={m.cellActions({ n: i + 1 })}>
                      {#snippet items(close)}
                        {#if shown && editable}
                          {@render item(m.editText(), close, () => void focusCell(i, true))}
                        {/if}
                        {#if editable}
                          {@render item(m.moveUp(), close, () => move(i, -1), i === 0)}
                          {@render item(m.moveDown(), close, () => move(i, 1), i === (nb?.cells.length ?? 0) - 1)}
                        {/if}
                        {#if canChart(c)}
                          {#if chartOf(c)}
                            {@render item(m.asTable(), close, () => setChart(c.id, undefined))}
                          {:else}
                            {@render item(m.asChart(), close, () => setChart(c.id, { x: "", y: "" }))}
                          {/if}
                        {/if}
                        {#if query}
                          <a
                            role="menuitem"
                            href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: query })}
                            onclick={close}
                          >
                            {m.profile()}
                          </a>
                        {/if}
                        {#if hasOutput(c.id)}
                          {@render item(m.clearCell(), close, () => void clearOut(c.id), r?.busy)}
                        {/if}
                        {#if editable}{@render item(m.deleteCell(), close, () => remove(i), false, true)}{/if}
                      {/snippet}
                    </MoreMenu>
                  </span>
                {/if}
              </div>
              {#if c.kind === "python" && py}
                <PyOutput
                  out={py.outputs[c.id]}
                  run={py.runs[c.id]}
                  label={m.result({ n: i + 1 })}
                  earlier={earlier(c)}
                />
              {/if}
              {#if stored?.[c.id]}
                <PyOutput
                  out={{ ...emptyOutput(), items: stored[c.id] ?? [] }}
                  run={undefined}
                  label={m.storedLabel()}
                  note={m.storedLabel()}
                />
              {/if}
              {#if c.kind === "sql" && (r || sqlStored[c.id])}
                {@const kept = sqlStored[c.id]}
                <SqlOutput
                  run={r}
                  source={r?.source}
                  stored={kept && storedSql(kept)}
                  label={m.result({ n: i + 1 })}
                  earlier={earlier(c)}
                  note={r?.note}
                  sessionState={r?.statement?.state === "succeeded" && startsSessionState(r.source ?? c.source)}
                  chart={canChart(c) ? chartOf(c) : undefined}
                  onpick={(p) => setChart(c.id, p)}
                />
              {/if}
            </li>
          {/each}
        </ol>
        {#if editable}
          <div class="nb-foot" role="group" aria-label={m.addCell()}>
            <button type="button" class="k-btn" onclick={() => add("sql")}>
              <Icon name="plus" small />{m.addSql()}
            </button>
            <button type="button" class="k-btn" onclick={() => add("python")}>
              <Icon name="plus" small />{m.addPython()}
            </button>
            <button type="button" class="k-btn" onclick={() => add("markdown")}>
              <Icon name="plus" small />{m.addMarkdown()}
            </button>
          </div>
        {/if}
      {/if}
    {/if}
  {/if}
</div>

{#if versionsOver}
  <dialog bind:this={drawer} class="sqlx-drawer" aria-label={m.versions()} onclose={() => (versionsOver = false)}>
    <header>
      <h2>{m.versions()}</h2>
      <button
        type="button"
        class="k-btn k-btn--icon k-btn--ghost"
        aria-label={sectionWords.close()}
        onclick={() => drawer?.close()}
      >
        <Icon name="x" />
      </button>
    </header>
    {@render past()}
  </dialog>
{/if}
