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
  import "#lib/notebooks/notebook.css";
  import { onDestroy, tick, untrack } from "svelte";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import ComputePicker from "#lib/computes/ComputePicker.svelte";
  import { storedChoice } from "#lib/computes/current.svelte.ts";
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import { price } from "#lib/computes/model.ts";
  import { pickCompute } from "#lib/computes/picker.ts";
  import { defaultComputeQuery, usableComputesQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/notebook.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { meQuery } from "#lib/session.ts";
  import { NotebookSaver, type NotebookSaveState } from "#lib/notebooks/autosave.ts";
  import {
    holderOf,
    openSession,
    readRelayNotebook,
    readSession,
    readPresence,
    releasePresence,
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
  import GitPanel from "#lib/notebooks/GitPanel.svelte";
  import { GIT_SERVED } from "#lib/notebooks/served.ts";
  import CellEditor from "#lib/notebooks/CellEditor.svelte";
  import KernelBar from "#lib/notebooks/KernelBar.svelte";
  import { emptyOutput, fileOutputs, sourceHash, type OutputItem } from "#lib/notebooks/outputs.ts";
  import PyOutput from "#lib/notebooks/PyOutput.svelte";
  import { PythonKernel } from "#lib/notebooks/pykernel.svelte.ts";
  import Versions from "#lib/notebooks/Versions.svelte";
  import {
    changeKind,
    codeKindNear,
    commandKey,
    deleteCell,
    insertCell,
    moveCell,
    notebookName,
    readNotebook,
    serializeNotebook,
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
  import { offerOf } from "#lib/requests/offer.ts";
  import { leavesSession } from "#lib/session-over.ts";
  import Refused from "#lib/requests/Refused.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const props: { ws: string; file: string } = $props();
  const me = createQuery(() => meQuery());
  // Fixed for this page's life: a save or a release that ends after the person left is still this notebook's.
  const { ws, file } = untrack(() => ({ ws: props.ws, file: props.file }));

  const usable = createQuery(() => usableComputesQuery(ws));
  const wsDefault = createQuery(() => defaultComputeQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const compute = $derived(pickCompute(usable.data?.items ?? [], storedChoice(ws), wsDefault.data));
  const noCompute = $derived(usable.isSuccess && !wsDefault.isPending && compute === null);
  const cost = $derived(price(sizes.data?.items.find((z) => z.name === compute?.size)));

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
  // Editing was given to an `open()` that has not taken it on, and it is this tab's to give back.
  let pending = false;

  const editable = $derived(right === "edit" && nb !== undefined && nb.readOnly === undefined && !stoppedSaving());
  function stoppedSaving(): boolean {
    return saveState.kind === "taken-over" || saveState.kind === "changed";
  }

  // Cells and selection: command mode when the focus is on a cell, edit mode inside its editor.
  let selected = $state(0);
  let pendingD = false;
  const cellEls: Record<string, HTMLElement> = {};
  const editors: Record<string, CellEditor> = {};
  // Each SQL cell's last run: its counter ([n], per page as Jupyter's; none for a run another visit started and this
  // page follows), the source it ran, and what there is to say about its stored result.
  type CellRun = SqlRun & {
    no: number;
    n?: number;
    busy: boolean;
    source?: string;
    sourceHash?: string;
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
    const of = { no, sourceHash: c.source_hash };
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

  // Versions: the panel, the earlier version open read-only, and what the last restore left to say.
  let versionsOpen = $state(false);
  let versionsPanel = $state<Versions>();
  let viewing = $state<{ v: FileVersion; nb: Notebook }>();
  let viewNo = 0;
  let restoring = $state(false);
  let versionNote = $state<{ text: string; reload?: boolean }>();

  const versionTime = (iso: string) =>
    new Intl.DateTimeFormat(locale(), { timeZone: timeZone(), dateStyle: "medium", timeStyle: "short" }).format(
      new Date(iso),
    );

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
      versionsOpen = false;
      await reload();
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

  /**
   * The person holds editing already, so from another tab: a ticket only renews that hold, and this page must not
   * give it back. Not known counts as held; a hold nobody renews lapses by itself.
   */
  async function heldByMe(): Promise<boolean> {
    try {
      const { holder } = await readPresence(ws, file);
      return holder !== undefined && (me.data === undefined || holder.id === me.data.id);
    } catch {
      return true;
    }
  }

  // The person's tabs and devices share one editing hold, so a release may take it from under another of them. That
  // one asks for it again: this browser's tabs are told at once, and a save refused for it asks too.
  const holdChannel = `krishiv.notebook.hold.${file}`;
  const holds = new BroadcastChannel(holdChannel);
  holds.onmessage = () => {
    if (right === "edit" && !gone) renew("edit");
  };
  onDestroy(() => holds.close());

  function release(): void {
    void releasePresence(ws, file).then(() => {
      // A channel of its own: the page's is closed by now when the person left.
      const c = new BroadcastChannel(holdChannel);
      c.postMessage(null);
      c.close();
    });
  }

  function giveBack(): void {
    if (!pending) return;
    pending = false;
    release();
  }

  async function write(text: string, token: string): Promise<string> {
    const put = (): Promise<string> => saveRelayNotebook(file, ticket, text, token);
    return put().catch(async (e: unknown) => {
      if (!isNamed(e, BEING_EDITED)) throw e;
      // Once: refused again, or the ticket refused because someone else edits, and the page turns read-only.
      // What they saved meanwhile is kept either way: the write names the version it read.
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
      // Read first, edit asked for after: a notebook that does not open is then never held against other people,
      // and nothing has to be given back that another tab of the person holds.
      ticket = await ticketOf("read");
      let doc = await readRelayNotebook(file, ticket);
      // Left meanwhile: editing is not asked for, nothing would give it back.
      if (gone) return;
      // Nothing can be saved, so the page does not hold editing against other people.
      let r: TicketRight = "read";
      if (!doc.saving_unavailable) {
        const elsewhere = right !== "edit" && (await heldByMe());
        if (gone) return;
        try {
          ticket = await ticketOf("edit");
          r = "edit";
          pending = !elsewhere;
        } catch (e) {
          holder = holderOf(e);
          // Someone else edits, or the person may only read: the page stays read-only.
          if (holder === undefined && !(e instanceof ApiError && e.status === 403)) throw e;
        }
        // Another editor may have saved and left since the first read: what is edited is read while editing is held.
        if (r === "edit" && !gone) doc = await readRelayNotebook(file, ticket);
      }
      if (gone) return giveBack();
      pending = false;
      right = r;
      meta = doc;
      py?.dispose();
      py = new PythonKernel({ ws, file, pageTicket: () => ticket, onSql: onStoredSql });
      runs = {};
      sqlStored = {};
      sqlStore = newSqlStore();
      void py.showStored();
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
              onState: (s) => (saveState = s),
              text: serializeNotebook(nb),
              token: doc.version_token,
            })
          : undefined;
      startRenewal(r);
    } catch (e) {
      if (pending) right = "read"; // given back here, so leaving does not do it again
      giveBack();
      openError = e;
    } finally {
      loading = false;
    }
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
    renewTimer = setInterval(() => renew(r), TICKET_RENEW_MS);
  }

  function renew(r: TicketRight): void {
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
    const id = nb.cells[selected]?.id;
    if (!id) return;
    if (edit && editable) editors[id]?.focus();
    else cellEls[id]?.focus();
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
    if (c.kind === "python") return session ? ((await py?.run(c.id, c.source)) ?? false) : false;
    // The session's compute, so SQL and Python cells run on one (a refused move keeps the old one); SQL needs no
    // session: it runs where kernels are off too.
    const on = session?.compute ?? compute?.name;
    if (on === undefined) return false;
    const n = ++counter;
    const no = ++runNo;
    const id = c.id;
    const source = c.source;
    const of = { no, n, source };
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
        if (execution !== undefined) to ??= sourceHash(source).then((h) => store.begin(id, execution, h));
      },
      stopped,
    );
    if (stopped()) return false;
    runs[id] = { ...r, ...of, busy: false };
    void to?.then((t) => storeEnd(id, no, r, t));
    return r.statement?.state === "succeeded";
  }

  async function runCell(i: number, advance: boolean): Promise<void> {
    const c = nb?.cells[i];
    if (!c) return;
    void execute(c);
    if (advance) {
      if (i === (nb?.cells.length ?? 0) - 1 && editable) add(c.kind === "markdown" ? "sql" : c.kind, "below", i);
      else await focusCell(i + 1);
    }
  }

  let runningAll = $state(false);

  /** "Run all": each cell after the one above it ended, to the first that fails (Jupyter's order). */
  async function runAll(): Promise<void> {
    if (!nb || runningAll) return;
    runningAll = true;
    const load = loadNo;
    try {
      for (const id of nb.cells.map((c) => c.id)) {
        if (gone || load !== loadNo) return;
        // Read now: the person may have changed or deleted the cell while those above it ran.
        const c = nb?.cells.find((x) => x.id === id);
        if (c && !(await execute(c))) return;
      }
    } finally {
      runningAll = false;
    }
  }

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
    py?.dispose();
    const s = saver;
    const editing = right === "edit";
    // The page as "Back" may show it again holds nothing.
    right = "read";
    // A read still on its way must not keep others waiting: what it acquired goes back now.
    if (editing) pending = false;
    else giveBack();
    void (s ? s.flush() : Promise.resolve()).finally(() => {
      s?.dispose();
      if (editing) release();
    });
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

<svelte:window onbeforeunload={beforeUnload} onpagehide={leave} onpageshow={shownAgain} />
<svelte:head>
  <title>{title} · {inWorkspace(ws)}{frame.productName()}</title>
</svelte:head>
<div class="k-page">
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
    {#snippet saved()}
      {#if editable || saveState.kind !== "saved"}
        <span class="nb-saved" role="status" aria-live="polite">
          {#if saveState.kind === "saved"}
            <Icon name="check" small />{m.saved()}
          {:else if saveState.kind === "saving"}
            {m.saving()}
          {:else if saveState.kind === "dirty"}
            {m.notSavedYet()}
          {:else if saveState.kind === "retrying"}
            {saveState.error instanceof ApiError && saveState.error.code === "quota_exceeded"
              ? saveState.error.message
              : m.retrying()}
          {/if}
        </span>
      {/if}
    {/snippet}
    <PageHead {title} lead={m.inVolume({ path: meta.path, volume: meta.volume })} badge={saved} />

    {#if saveState.kind === "changed"}
      <div class="k-callout k-callout--warn nb-alert" role="alert">
        <Icon name="warn" />
        <div>
          <strong>{m.changedTitle()}</strong>
          <p>{m.changedBody()}</p>
          <p><button type="button" class="k-btn k-btn--sm" onclick={() => void reload()}>{m.reload()}</button></p>
        </div>
      </div>
    {:else if readOnlyNote}
      <p class="k-callout nb-note" role="note"><Icon name="info" /><span>{readOnlyNote}</span></p>
    {/if}
    {#if nb.storedOutputs}
      <div class="k-callout nb-note" role="note">
        <Icon name="info" />
        <div>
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
      </div>
    {/if}
    {#if nb.idsAssigned && !editable}
      <p class="k-callout nb-note" role="note"><Icon name="info" /><span>{m.idsNote()}</span></p>
    {/if}

    {#if versionsOpen}
      <Versions
        bind:this={versionsPanel}
        {ws}
        vol={meta.volume_id}
        path={meta.path}
        onOpen={(v) => void openVersion(v)}
        onClose={() => {
          versionsOpen = false;
          backToCurrent();
        }}
      />
    {/if}
    {#if gitOpen && place}
      <GitPanel
        {ws}
        folder={place.folder}
        inRepo={place.inRepo}
        beforeRun={flushForGit}
        onChanged={afterGit}
        alive={() => !gone}
        onClose={() => (gitOpen = false)}
      />
    {/if}
    {#if versionNote}
      <p class="k-callout nb-note" role="status">
        <Icon name="info" /><span>{versionNote.text}</span>
        {#if versionNote.reload}
          <button type="button" class="k-btn k-btn--sm" onclick={() => void reload()}>{m.reload()}</button>
        {/if}
      </p>
    {/if}

    {#if viewing}
      {@const v = viewing.v}
      <div class="k-callout nb-alert nb-viewing" role="region" aria-labelledby="nb-viewing-h">
        <Icon name="info" />
        <div>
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
      </div>
      <ol class="nb-cells" aria-label={m.cells()}>
        {#each viewing.nb.cells as c, i (`${v.version}:${c.id}`)}
          <li class="nb-cell" aria-label={m.cellLabel({ n: i + 1, kind: kindName(c) })}>
            <div class="nb-cell-bar"><span class="k-badge k-badge--nodot">{kindName(c)}</span></div>
            <CellEditor initial={c.source} kind={c.kind} label={m.editorLabel({ n: i + 1 })} readOnly />
          </li>
        {/each}
      </ol>
    {:else}
      <div class="nb-toolbar" role="toolbar" aria-label={m.toolbar()}>
        {#if noCompute}
          <span class="nb-nocompute" title={m.noComputeTitle()}>{m.noCompute()}</span>
        {:else}
          <button
            type="button"
            class="k-btn k-btn--primary"
            onclick={() => void runAll()}
            disabled={!nb.cells.some(canRun) || moving || runningAll}
          >
            <Icon name="play" small />{m.runAll()}
          </button>
          <ComputePicker {ws} compact />
          {#if cost}<span class="nb-cost hide-phone">{m.priceLine({ price: cost })}</span>{/if}
          {#if py && (py.kernel || nb.cells.some((c) => c.kind === "python"))}<KernelBar kernel={py} />{/if}
        {/if}
        <div class="nb-tools">
          {#if editable}
            <span class="nb-add">
              <span class="nb-add-label">{m.addCell()}</span>
              <button type="button" class="k-btn" onclick={() => add("sql")}>{m.addSql()}</button>
              <button type="button" class="k-btn" onclick={() => add("python")}>{m.addPython()}</button>
              <button type="button" class="k-btn" onclick={() => add("markdown")}>{m.addMarkdown()}</button>
            </span>
          {/if}
          <Dropdown label={m.more()}>
            {#snippet button()}<Icon name="more" small />{/snippet}
            {#snippet items(close)}
              <button
                type="button"
                role="menuitem"
                onclick={() => {
                  close();
                  void clearOut();
                }}
              >
                {m.clearAll()}
              </button>
              <button
                type="button"
                role="menuitem"
                onclick={() => {
                  close();
                  void downloadMine();
                }}
              >
                {m.downloadMine()}
              </button>
              <button
                type="button"
                role="menuitem"
                onclick={() => {
                  close();
                  versionsOpen = true;
                }}
              >
                {m.versions()}
              </button>
              {#if place}
                <button
                  type="button"
                  role="menuitem"
                  onclick={() => {
                    close();
                    gitOpen = true;
                  }}
                >
                  {m.git()}
                </button>
              {/if}
            {/snippet}
          </Dropdown>
        </div>
      </div>
      {#if moveFailed}
        <p class="k-callout k-callout--warn nb-note" role="alert">
          <Icon name="warn" /><span>{m.moveFailed(moveFailed)}</span>
          <button type="button" class="k-btn k-btn--sm" onclick={() => void followPicker()}>{m.tryAgain()}</button>
        </p>
      {/if}
      {#if outputNote}
        <p class="k-callout nb-note" role="status"><Icon name="info" /><span>{outputNote}</span></p>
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
        <p class="nb-keys hide-phone">{m.keysHint()}</p>
        <ol class="nb-cells" aria-label={m.cells()}>
          {#each nb.cells as c, i (`${loadNo}:${c.id}`)}
            {@const r = runs[c.id]}
            {@const count = c.kind === "python" ? py?.runs[c.id] : undefined}
            <!-- Jupyter's command mode: the cell itself takes the focus and the keys (A, B, M, Y, D D, Enter). -->
            <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
            <li
              class="nb-cell"
              class:is-selected={i === selected}
              tabindex="0"
              aria-label={m.cellLabel({ n: i + 1, kind: kindName(c) })}
              aria-current={i === selected ? "true" : undefined}
              bind:this={cellEls[c.id]}
              onkeydown={(e) => onCellKey(e, i)}
              onfocus={() => (selected = i)}
            >
              <div class="nb-cell-bar">
                <span class="nb-count" aria-hidden="true">
                  [{count?.state === "waiting" || count?.state === "running" ? "*" : (count?.count ?? r?.n ?? " ")}]
                </span>
                <span class="k-badge k-badge--nodot">{kindName(c)}</span>
                {#if c.kind === "sql" || c.kind === "python"}
                  <button
                    type="button"
                    class="k-btn k-btn--ghost k-btn--sm"
                    aria-label={m.runCell()}
                    title={m.runCell()}
                    disabled={!canRun(c) || r?.busy || count?.state === "waiting"}
                    onclick={() => void runCell(i, false)}
                  >
                    <Icon name="play" small />
                  </button>
                {/if}
                {#if hasOutput(c.id)}
                  <button
                    type="button"
                    class="k-btn k-btn--ghost k-btn--sm"
                    aria-label={m.clearCell()}
                    title={m.clearCell()}
                    disabled={r?.busy}
                    onclick={() => void clearOut(c.id)}
                  >
                    <Icon name="erase" small />
                  </button>
                {/if}
                {#if editable}
                  <span class="nb-cell-tools">
                    <button
                      type="button"
                      class="k-btn k-btn--ghost k-btn--sm nb-up"
                      aria-label={m.moveUp()}
                      title={m.moveUp()}
                      disabled={i === 0}
                      onclick={() => move(i, -1)}
                    >
                      <Icon name="cd" small />
                    </button>
                    <button
                      type="button"
                      class="k-btn k-btn--ghost k-btn--sm"
                      aria-label={m.moveDown()}
                      title={m.moveDown()}
                      disabled={i === nb.cells.length - 1}
                      onclick={() => move(i, 1)}
                    >
                      <Icon name="cd" small />
                    </button>
                    <button
                      type="button"
                      class="k-btn k-btn--ghost k-btn--sm"
                      aria-label={m.deleteCell()}
                      title={m.deleteCell()}
                      onclick={() => remove(i)}
                    >
                      <Icon name="x" small />
                    </button>
                  </span>
                {/if}
              </div>
              <CellEditor
                bind:this={editors[c.id]}
                initial={c.source}
                kind={c.kind}
                label={m.editorLabel({ n: i + 1 })}
                readOnly={!editable || c.raw === true}
                onChange={(t) => onCellText(c.id, t)}
                onRun={(advance) => void runCell(i, advance)}
                onEscape={() => void focusCell(i)}
                onFocus={() => (selected = i)}
              />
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
                  {ws}
                  run={r}
                  stored={kept && storedSql(kept)}
                  label={m.result({ n: i + 1 })}
                  earlier={earlier(c)}
                  note={r?.note}
                  sessionState={r?.statement?.state === "succeeded" && startsSessionState(r.source ?? c.source)}
                />
              {/if}
            </li>
          {/each}
        </ol>
      {/if}
    {/if}
  {/if}
</div>
