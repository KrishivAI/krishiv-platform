// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The notebook page's Python kernel: starts the
// session's kernel through the relay and times its five stages, opens the kernel socket (`kernel.ts`), runs cells
// as Jupyter `execute_request`s, interrupts and restarts with Jupyter messages, stops through `platformd`, and keeps
// each cell's output by the bridge's numbering (`outputs.ts`), reading the stored outputs first on every socket.
import { ApiError } from "#lib/api/client.ts";
import {
  isKernelCell,
  readOutputs,
  readSession,
  requestTicket,
  startKernel,
  stopKernel,
  type Kernel,
  type NotebookSession,
  type StoredCell,
} from "./calls.ts";
import { KernelConnection, socketUrl, type ConnectionState, type SocketLike } from "./kernel.ts";
import { applyMessage, applyRead, emptyOutput, needsRead, release, type CellOutput } from "./outputs.ts";
import {
  executeRequest,
  interruptRequest,
  kernelInfoRequest,
  newMsgId,
  numbering,
  restartRequest,
  type CellTableRow,
  type JupyterMessage,
  type ShownExecution,
} from "./wire.ts";

export const STAGES = ["queued", "sandbox", "environment", "kernel", "session"] as const;
export type Stage = (typeof STAGES)[number];

/** A start stage as the page shows it: done with its time, the current one, or still to come. */
export interface StageView {
  stage: Stage;
  state: "done" | "current" | "waiting";
  ms?: number;
}

/** A cell's run as the toolbar and the counter show it; `unknown`: it ended while the page was not connected. */
export interface CellRun {
  state: "waiting" | "running" | "ok" | "error" | "aborted" | "unknown";
  /** The kernel's execution count (`[n]`), from its `execute_input`. */
  count?: number;
  /** When it began, by the page's clock. */
  started?: number;
  /** How long it took, once it ended. */
  ms?: number;
}

/** How often the page reads the session while the kernel starts (until `kernel.state` is on the stream). */
export const START_POLL_MS = 1_000;

export interface PythonKernelOptions {
  ws: string;
  file: string;
  /** The page's own ticket (`edit` or `read`), for the stored-outputs read. */
  pageTicket: () => string;
  /** SQL cells' stored results: the outputs read carries every cell, and these have no kernel and no numbers. */
  onSql?: (cells: StoredCell[]) => void;
  /** Tests pass their own socket. */
  open?: (url: string, protocol: string) => SocketLike;
}

/**
 * When a run began, by the page's clock. A run this page sent begins now; one it hears of again after a while began
 * when the kernel says.
 */
function startOf(run: CellRun | undefined, said: unknown): number {
  if (run?.started !== undefined && run.state === "running") return run.started;
  const at = typeof said === "string" ? Date.parse(said) : NaN;
  return run?.state === "waiting" || !Number.isFinite(at) ? Date.now() : Math.min(at, Date.now());
}

const isGone = (e: unknown) => e instanceof ApiError && (e.status === 404 || e.status === 410);

export class PythonKernel {
  kernel = $state<Kernel>();
  /** Starting: the stages with their times (measured by the page from the session reads). */
  stages = $state<StageView[]>([]);
  connection = $state<ConnectionState>({ kind: "closed" });
  /** The kernel said `busy` and not yet `idle`. */
  busy = $state(false);
  /** The kernel said either on this connection: until then the page does not know whether a cell runs. */
  statusSeen = $state(false);
  /** "Stop" was pressed for a run that the kernel has, with no connection: it goes out once there is one. */
  stopsLater = $state(false);
  startError = $state<unknown>();
  outputs = $state<Record<string, CellOutput>>({});
  runs = $state<Record<string, CellRun>>({});
  /** `execute_request` msg id -> the source it ran, for this page's runs ("results from an earlier version"). */
  ranSource = $state<Record<string, string>>({});

  #o: PythonKernelOptions;
  #session: NotebookSession | undefined;
  #conn: KernelConnection | undefined;
  #starting: Promise<boolean> | undefined;
  #disposed = false;
  /** The page's client session id in Jupyter headers. */
  #client = newMsgId();
  /** `execute_request` msg id -> cell id: messages that carry no cell id are still the cell's. */
  #requests: Record<string, string> = {};
  /** Cell id -> its latest `execute_request`: only that one's reply ends the cell's run. */
  #latest: Record<string, string> = {};
  /** Cell id -> the run that the kernel has, while a newer one of the cell still waits: it shows again when that one is
   *  taken back. `id`: its request, when this page sent it. */
  #earlier: Record<string, { id: string | undefined; run: CellRun }> = {};
  /** Runs that wait for the kernel to start; one the person takes back leaves and is not sent. */
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- not shown on the page
  #starters = new Set<string>();
  /** The last replay answer's cell table, by cell id. */
  #table: Record<string, CellTableRow> = {};
  /** `execute_request` msg id -> what its run's end calls, with whether it ended well. */
  #ends: Record<string, (ok: boolean) => void> = {};
  /** Cell id -> the execution that its `running` state came from; also one that this page did not start. */
  #running: Record<string, string | undefined> = {};
  /**
   * After a reconnect: the `kernel_info_request` sent and what has ended by the time it is answered: this page's
   * runs, and the executions of other cells shown as running (a reload forgot their request).
   */
  #asked: { msgId: string; runs: string[]; shown: [cell: string, execution: string | undefined][] } | undefined;
  /** Cell id -> the number of its last stored read: an answer that a later read overtook is dropped. */
  #reads: Record<string, number> = {};
  /** The read of the stored outputs at the notebook's open: a connection's own read waits for it. */
  #opening: Promise<void> | undefined;

  constructor(options: PythonKernelOptions) {
    this.#o = options;
  }

  /**
   * The notebook session changed (made, or moved to another compute). A kernel that runs already (the page was
   * reloaded in the middle of a cell) is attached to at once, so its output and its state show without a run.
   */
  setSession(s: NotebookSession | undefined): void {
    this.#session = s;
    const k = s?.kernels.find((x) => x.language === "python" && x.state !== "stopped");
    if (!k || this.kernel || this.#disposed) return;
    this.kernel = k;
    void this.ensure();
  }

  get ready(): boolean {
    return this.kernel?.state === "ready" && this.connection.kind === "open";
  }

  /** Whether Interrupt may have something to stop: the kernel is busy, or has not said yet on this connection. */
  get interruptible(): boolean {
    return this.ready && (this.busy || !this.statusSeen);
  }

  /**
   * Runs `code` as the cell's; starts the kernel first when there is none. Answers at the run's end: whether it
   * ended well (false too when it never started, or the kernel stopped or restarted under it).
   */
  async run(cellId: string, code: string): Promise<boolean> {
    const req = executeRequest(this.#client, cellId, code);
    const [before, last] = [this.runs[cellId], this.#latest[cellId]];
    const has = last !== undefined && !this.#starters.has(last) && this.#conn && !this.#conn.waits(last);
    if (before?.state === "running" || (before?.state === "waiting" && has))
      this.#earlier[cellId] = { id: last, run: before };
    this.#requests[req.header.msg_id] = cellId;
    this.#latest[cellId] = req.header.msg_id;
    this.ranSource[req.header.msg_id] = code;
    this.runs[cellId] = { state: "waiting", count: this.runs[cellId]?.count };
    this.#starters.add(req.header.msg_id);
    if (!(await this.ensure())) {
      this.#starters.delete(req.header.msg_id);
      if (this.#latest[cellId] === req.header.msg_id) delete this.runs[cellId];
      return false;
    }
    // The kernel may have stopped between its start and here, or the person took the run back.
    if (!this.#starters.delete(req.header.msg_id) || !this.#conn) return false;
    const ended = new Promise<boolean>((resolve) => (this.#ends[req.header.msg_id] = resolve));
    this.#conn.send(req);
    return ended;
  }

  /**
   * "Stop": the runs that the kernel has not got (it starts, or the socket is away) are not sent, and the kernel is
   * interrupted; with no connection that waits for the next one (`stopsLater`).
   */
  stopRuns(): void {
    for (const id of this.#starters) this.#forget(id);
    this.#starters.clear();
    for (const id of Object.keys(this.#ends)) {
      if (!this.#conn?.unsend(id)) continue;
      this.#forget(id);
      this.#end(id, false);
    }
    if (this.interruptible) {
      this.interrupt();
      return;
    }
    const away = this.connection.kind === "connecting" || this.connection.kind === "reconnecting";
    const has = Object.values(this.runs).some((r) => r.state === "waiting" || r.state === "running");
    if (!this.#conn || !away || !has || this.stopsLater) return;
    this.stopsLater = true;
    this.interrupt();
  }

  /** The cell no longer waits for this run; a later run of the cell stays. */
  #forget(msgId: string): void {
    const cell = this.#requests[msgId];
    if (cell === undefined || this.#latest[cell] !== msgId) return;
    const earlier = this.#earlier[cell];
    delete this.#earlier[cell];
    delete this.#latest[cell];
    delete this.runs[cell];
    if (!earlier) return;
    this.runs[cell] = earlier.run;
    if (earlier.id !== undefined) this.#latest[cell] = earlier.id;
  }

  /**
   * The replay gives back outputs, not replies: a run that ended while the socket was down would wait for ever. So
   * the kernel is asked something it answers only after the runs it already has.
   */
  #askEnded(conn: KernelConnection): void {
    const runs = Object.keys(this.#ends).filter((id) => !conn.waits(id));
    const shown = Object.keys(this.runs)
      .filter((cell) => this.runs[cell]?.state === "running" && !this.#waited(cell))
      .map((cell): [string, string | undefined] => [cell, this.#running[cell]]);
    this.#asked = undefined;
    if (runs.length === 0 && shown.length === 0) return;
    const ask = kernelInfoRequest(this.#client);
    this.#asked = { msgId: ask.header.msg_id, runs, shown };
    conn.send(ask);
  }

  /** Whether a run of this page still waits for the cell's reply. */
  #waited(cell: string): boolean {
    const id = this.#latest[cell];
    return id !== undefined && this.#ends[id] !== undefined;
  }

  /** The kernel answered: the runs asked about whose reply has not come have lost it. How they ended is not known. */
  #endLost({ runs, shown }: { runs: readonly string[]; shown: readonly [string, string | undefined][] }): void {
    for (const [cell, execution] of shown) {
      // A run that started after the question goes on.
      if (this.runs[cell]?.state !== "running" || this.#running[cell] !== execution || this.#waited(cell)) continue;
      this.runs[cell] = { state: "unknown", count: this.runs[cell]?.count };
    }
    for (const id of runs) {
      if (!this.#ends[id]) continue;
      const cell = this.#requests[id];
      if (cell !== undefined && this.#latest[cell] === id) {
        this.runs[cell] = { state: "unknown", count: this.runs[cell]?.count };
      } else if (cell !== undefined && this.#earlier[cell]?.id === id) {
        this.#earlier[cell].run = { state: "unknown", count: this.#earlier[cell].run.count };
      }
      this.#end(id, false);
    }
  }

  #end(msgId: string, ok: boolean): void {
    this.#ends[msgId]?.(ok);
    delete this.#ends[msgId];
  }

  /** No run goes on (the kernel stopped, restarted or went): each waiting or running cell says aborted. */
  #abortRuns(keepCounts: boolean): void {
    this.stopsLater = false;
    this.#earlier = {};
    for (const [id, r] of Object.entries(this.runs)) {
      if (r.state === "waiting" || r.state === "running")
        this.runs[id] = keepCounts ? { state: "aborted", count: r.count } : { state: "aborted" };
    }
    for (const id of Object.keys(this.#ends)) this.#end(id, false);
  }

  /** Starts the kernel (or attaches to the running one) and opens its socket; false when it could not. */
  ensure(): Promise<boolean> {
    if (this.#conn && this.kernel && this.kernel.state !== "stopped") return Promise.resolve(true);
    this.#starting ??= this.#start().finally(() => (this.#starting = undefined));
    return this.#starting;
  }

  async #start(): Promise<boolean> {
    const s = this.#session;
    if (!s) return false;
    this.startError = undefined;
    try {
      let k = this.kernel?.state === "stopped" ? undefined : this.kernel;
      if (!k) {
        const t = await requestTicket(this.#o.ws, { file_id: this.#o.file, right: "run" });
        if (t.kind !== "ticket") return false;
        k = await startKernel(s.id, t.ticket.ticket);
        this.kernel = k;
      }
      k = await this.#untilReady(s.id, k);
      if (this.#disposed || k.state !== "ready") return false;
      this.#connect(k);
      return true;
    } catch (e) {
      if (!this.#disposed) this.startError = e;
      return false;
    }
  }

  /** Reads the session until the kernel is ready (a first start, or a restart under way), timing each stage as the page sees it change. */
  async #untilReady(s: string, k: Kernel): Promise<Kernel> {
    const entered: Partial<Record<Stage, number>> = {};
    const seen = (stage: Stage | undefined, now: number) => {
      const at = stage === undefined ? STAGES.length : STAGES.indexOf(stage);
      // A stage the page never saw (it was quicker than a read) counts as done with no time.
      for (let i = 0; i <= Math.min(at, STAGES.length - 1); i++) {
        const st = STAGES[i] as Stage;
        entered[st] ??= now;
      }
      this.stages = STAGES.map((st, i): StageView => {
        const from = entered[st];
        if (i < at) {
          const next = entered[STAGES[i + 1] as Stage] ?? now;
          return { stage: st, state: "done", ms: from === undefined ? undefined : next - from };
        }
        return { stage: st, state: i === at ? "current" : "waiting" };
      });
    };
    while ((k.state === "starting" || k.state === "restarting") && !this.#disposed) {
      // A restart has no stages: the bar says that it restarts.
      if (k.state === "starting") seen(k.stage, Date.now());
      await new Promise((r) => setTimeout(r, START_POLL_MS));
      const read = await readSession(this.#o.ws, s);
      k = read.kernels.find((x) => x.id === k.id) ?? { ...k, state: "stopped", reason: "crash" };
      this.kernel = k;
    }
    if (k.state === "ready") seen(undefined, Date.now());
    return k;
  }

  #connect(k: Kernel): void {
    this.#conn?.close();
    this.#table = {};
    this.statusSeen = false;
    const conn = new KernelConnection(
      {
        url: socketUrl(`/k/${encodeURIComponent(k.id)}/channels`),
        ticket: async () => {
          const t = await requestTicket(this.#o.ws, { file_id: this.#o.file, right: "run", kernel_id: k.id });
          if (t.kind !== "ticket") throw new ApiError(409, undefined);
          return t.ticket.ticket;
        },
        shown: async () => {
          await this.#opening;
          return this.#readStored();
        },
        onReplay: (r) => {
          this.#table = Object.fromEntries(r.cells.map((c) => [c.cell_id, c]));
          for (const l of r.lost) {
            const o = this.outputs[l.cell_id];
            if (o?.execution === l.execution) this.outputs[l.cell_id] = { ...o, lost: o.lost + l.count };
          }
          for (const [cell, row] of Object.entries(this.#table)) {
            if (needsRead(this.outputs[cell] ?? emptyOutput(), row)) void this.#readCell(cell);
          }
          this.#askEnded(conn);
        },
        onMessage: (m) => this.#message(m),
        onState: (st) => {
          if (this.#conn !== conn) return;
          this.connection = st;
          // The queue, and so the interrupt, goes out with "open".
          if (st.kind === "open") this.stopsLater = false;
          if (st.kind === "gone") void this.#gone(k);
        },
        isGone,
        ...(this.#o.open ? { open: this.#o.open } : {}),
      },
      this.#client,
    );
    this.#conn = conn;
    conn.start();
  }

  /**
   * Shows the person's stored outputs at the notebook's open, with no kernel ("opening a notebook
   * shows the person's own last outputs"). A failed read shows none; a later connection reads them again.
   */
  showStored(): Promise<void> {
    this.#opening = this.#readStored().then(
      () => {},
      () => {
        // Nothing shown: the cells keep what they have.
      },
    );
    return this.#opening;
  }

  /** The stored outputs, read before each replay; answers what the page now shows, per cell. */
  async #readStored(): Promise<ShownExecution[]> {
    const cells = await readOutputs(this.#o.file, this.#o.pageTicket());
    this.#o.onSql?.(cells.filter((c) => !isKernelCell(c)));
    for (const c of cells.filter(isKernelCell)) {
      // `readFor` counts reads per connection: a new socket starts again, and the bridge sends what was held again.
      this.#reads[c.cell_id] = (this.#reads[c.cell_id] ?? 0) + 1;
      const cur = { ...(this.outputs[c.cell_id] ?? emptyOutput()), readFor: [], held: undefined };
      this.outputs[c.cell_id] = applyRead(cur, c);
    }
    for (const [id, o] of Object.entries(this.outputs)) {
      if (o.readFor.length > 0 || o.held) {
        this.#reads[id] = (this.#reads[id] ?? 0) + 1;
        this.outputs[id] = { ...o, readFor: [], held: undefined };
      }
    }
    return Object.entries(this.outputs).flatMap(([cell_id, o]) =>
      o.execution === undefined ? [] : [{ cell_id, execution: o.execution, seq: o.seq }],
    );
  }

  async #readCell(cell: string): Promise<void> {
    const no = (this.#reads[cell] = (this.#reads[cell] ?? 0) + 1);
    try {
      const [obj] = await readOutputs(this.#o.file, this.#o.pageTicket(), cell);
      if (this.#reads[cell] !== no) return;
      this.outputs[cell] = applyRead(
        this.outputs[cell] ?? emptyOutput(),
        obj && isKernelCell(obj) ? obj : undefined,
        this.#table[cell],
      );
    } catch {
      // What was held shows without the object; the next replay's table catches the rest.
      const o = this.outputs[cell];
      if (o && this.#reads[cell] === no) this.outputs[cell] = release(o);
    }
  }

  #message(m: JupyterMessage): void {
    const t = m.header.msg_type;
    const parent = m.parent_header.msg_id;
    const n = numbering(m);
    const cell = n?.cell_id ?? (parent === undefined ? undefined : this.#requests[parent]);

    if (t === "status") {
      const st = m.content.execution_state;
      if (st === "busy" || st === "idle") {
        this.busy = st === "busy";
        this.statusSeen = true;
      } else if (st === "restarting" && this.kernel) this.kernel = { ...this.kernel, state: "restarting" };
      else if (st === "starting" && this.kernel) this.kernel = { ...this.kernel, state: "ready" };
      return;
    }
    if (t === "kernel_info_reply") {
      const asked = this.#asked;
      if (asked && asked.msgId === parent) {
        this.#asked = undefined;
        this.#endLost(asked);
      }
      return;
    }
    if (t === "shutdown_reply" && this.kernel) {
      // A restart in place: the same kernel, the counters start again.
      this.kernel = { ...this.kernel, state: "ready" };
      this.busy = false;
      this.#abortRuns(false);
      return;
    }
    if (!cell) return;
    if (t === "execute_input" || t === "krishiv_execution_start") {
      const count = typeof m.content.execution_count === "number" ? m.content.execution_count : undefined;
      const run: CellRun = {
        state: "running",
        count: count ?? this.runs[cell]?.count,
        started: startOf(this.runs[cell], m.header.date),
      };
      this.runs[cell] = run;
      if (parent !== undefined && this.#latest[cell] === parent) delete this.#earlier[cell];
      else if (this.#earlier[cell]) this.#earlier[cell].run = run;
      this.#running[cell] = n?.execution ?? parent;
    } else if (t === "execute_reply") {
      const status = m.content.status;
      const endOf = (prev: CellRun | undefined): CellRun => ({
        state: status === "ok" ? "ok" : status === "aborted" ? "aborted" : "error",
        count: typeof m.content.execution_count === "number" ? m.content.execution_count : prev?.count,
        ms: prev?.started === undefined ? undefined : Math.max(0, Date.now() - prev.started),
      });
      const earlier = this.#earlier[cell];
      // Only the cell's latest request ends its run: an earlier one's reply says nothing of a newer run.
      if (parent === undefined || this.#latest[cell] === parent) {
        this.runs[cell] = endOf(this.runs[cell]);
        delete this.#earlier[cell];
      } else if (earlier && (earlier.id === undefined || earlier.id === parent)) earlier.run = endOf(earlier.run);
      if (parent !== undefined) this.#end(parent, status === "ok");
    }
    if (n) {
      const r = applyMessage(this.outputs[cell] ?? emptyOutput(), n, m, this.#table[cell]);
      this.outputs[cell] = r.out;
      if (r.effect === "read") void this.#readCell(cell);
    }
  }

  async #gone(k: Kernel): Promise<void> {
    this.#conn = undefined;
    this.busy = false;
    this.#abortRuns(true);
    let next: Kernel = { ...k, state: "stopped" };
    try {
      const s = this.#session ? await readSession(this.#o.ws, this.#session.id) : undefined;
      next = s?.kernels.find((x) => x.id === k.id) ?? next;
    } catch {
      // The stopped state stands without its reason.
    }
    if (next.state !== "stopped") next = { ...next, state: "stopped" };
    this.kernel = next;
  }

  interrupt(): void {
    this.#conn?.send(interruptRequest(this.#client));
  }

  restart(): void {
    if (!this.kernel) return;
    this.kernel = { ...this.kernel, state: "restarting" };
    this.#conn?.send(restartRequest(this.#client));
  }

  /** "Stop kernel": through `platformd`; outputs and the file stay. */
  async stop(): Promise<void> {
    const k = this.kernel;
    const s = this.#session;
    if (!k || !s) return;
    await stopKernel(this.#o.ws, s.id, k.id);
    this.#conn?.close();
    this.#conn = undefined;
    this.busy = false;
    this.connection = { kind: "closed" };
    this.#abortRuns(true);
    this.kernel = { ...k, state: "stopped", reason: "user" };
  }

  /** The relay cleared these cells' stored outputs: the page shows none for them (their run counts stay). */
  cleared(cells: readonly string[]): void {
    for (const id of cells) if (this.outputs[id]) this.outputs[id] = emptyOutput();
  }

  /** Reconnects now instead of waiting for the next attempt. */
  reconnect(): void {
    this.#conn?.retryNow();
  }

  dispose(): void {
    this.#disposed = true;
    this.#conn?.close();
    this.#conn = undefined;
    this.#abortRuns(true);
  }
}
