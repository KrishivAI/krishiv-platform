// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// Jupyter's kernel messages on the relay's socket: the `v1.kernel.websocket.jupyter.org`
// binary framing (Jupyter Server's), the messages the page sends (execute, interrupt, restart, replay), and the
// bridge's numbering in `metadata.krishiv`. No socket, no DOM.

/** The subprotocol the relay speaks (Jupyter Server's). */
export const SUBPROTOCOL = "v1.kernel.websocket.jupyter.org";

/** Jupyter's message spec version the page writes in its headers. */
export const PROTOCOL_VERSION = "5.3";

export type Channel = "shell" | "iopub" | "control" | "stdin";

export interface Header {
  msg_id: string;
  msg_type: string;
  session: string;
  username: string;
  date: string;
  version: string;
}

export interface JupyterMessage {
  channel: Channel;
  header: Header;
  /** `{}` when the message answers nothing. */
  parent_header: Partial<Header>;
  metadata: Record<string, unknown>;
  content: Record<string, unknown>;
  buffers?: ArrayBuffer[];
}

/**
 * The bridge's fields on each message it forwards or replays: `execution` is the
 * `execute_request`'s `msg_id`; `kernel_no` and `exec_no` the order key (`kernel_no` a label only); `seq` the
 * message's number in its execution (0 its start); `stored` false for a message that is never stored.
 */
export interface Numbering {
  execution: string;
  kernel_no: number;
  exec_no: number;
  cell_id?: string;
  seq: number;
  stored: boolean;
}

const isRecord = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);

/** The bridge's numbering of a message, when it carries a complete one. */
export function numbering(msg: Pick<JupyterMessage, "metadata">): Numbering | undefined {
  const k = msg.metadata.krishiv;
  if (!isRecord(k)) return undefined;
  const { execution, kernel_no, exec_no, cell_id, seq, stored } = k;
  if (typeof execution !== "string" || typeof seq !== "number" || !Number.isInteger(seq) || seq < 0) return undefined;
  if (typeof kernel_no !== "number" || typeof exec_no !== "number") return undefined;
  return {
    execution,
    kernel_no,
    exec_no,
    seq,
    stored: stored !== false,
    ...(typeof cell_id === "string" ? { cell_id } : {}),
  };
}

const encoder = new TextEncoder();
const decoder = new TextDecoder();

/**
 * One message as a binary frame of the v1 protocol: the count of offsets (n + 1 for n parts), the offsets (each
 * the start of a part, the last one the frame's end), all little-endian 64-bit, then the parts: the channel, the
 * header, the parent header, the metadata and the content as UTF-8 JSON, then the buffers.
 */
export function encodeMessage(msg: JupyterMessage): ArrayBuffer {
  const parts: Uint8Array[] = [
    encoder.encode(msg.channel),
    encoder.encode(JSON.stringify(msg.header)),
    encoder.encode(JSON.stringify(msg.parent_header)),
    encoder.encode(JSON.stringify(msg.metadata)),
    encoder.encode(JSON.stringify(msg.content)),
    ...(msg.buffers ?? []).map((b) => new Uint8Array(b)),
  ];
  const count = parts.length + 1;
  const head = 8 * (1 + count);
  const size = head + parts.reduce((n, p) => n + p.length, 0);
  const out = new ArrayBuffer(size);
  const view = new DataView(out);
  view.setBigUint64(0, BigInt(count), true);
  let at = head;
  parts.forEach((p, i) => {
    view.setBigUint64(8 * (1 + i), BigInt(at), true);
    new Uint8Array(out, at, p.length).set(p);
    at += p.length;
  });
  view.setBigUint64(8 * count, BigInt(at), true);
  return out;
}

/** A frame of the v1 protocol read back into a message; `undefined` for a frame that is not one. */
export function decodeMessage(frame: ArrayBuffer): JupyterMessage | undefined {
  try {
    const view = new DataView(frame);
    const count = Number(view.getBigUint64(0, true));
    if (count < 6 || 8 * (1 + count) > frame.byteLength) return undefined;
    const offsets = Array.from({ length: count }, (_, i) => Number(view.getBigUint64(8 * (1 + i), true)));
    for (let i = 1; i < offsets.length; i++) {
      if ((offsets[i] as number) < (offsets[i - 1] as number)) return undefined;
    }
    if ((offsets[count - 1] as number) > frame.byteLength) return undefined;
    const part = (i: number) =>
      new Uint8Array(frame, offsets[i] as number, (offsets[i + 1] as number) - (offsets[i] as number));
    const json = (i: number): unknown => JSON.parse(decoder.decode(part(i)));
    const channel = decoder.decode(part(0));
    if (channel !== "shell" && channel !== "iopub" && channel !== "control" && channel !== "stdin") return undefined;
    const header = json(1);
    const parent = json(2);
    const metadata = json(3);
    const content = json(4);
    if (!isRecord(header) || typeof header.msg_type !== "string" || typeof header.msg_id !== "string") return undefined;
    const buffers: ArrayBuffer[] = [];
    for (let i = 5; i < count - 1; i++) buffers.push(part(i).slice().buffer);
    return {
      channel,
      header: header as unknown as Header,
      parent_header: isRecord(parent) ? (parent as Partial<Header>) : {},
      metadata: isRecord(metadata) ? metadata : {},
      content: isRecord(content) ? content : {},
      ...(buffers.length > 0 ? { buffers } : {}),
    };
  } catch {
    return undefined;
  }
}

/** A new message id: a random UUID, as Jupyter's clients make them. */
export const newMsgId = (): string => crypto.randomUUID();

/** Makes a message of the page's client session `session`. */
export function message(
  session: string,
  channel: Channel,
  msg_type: string,
  content: Record<string, unknown>,
  metadata: Record<string, unknown> = {},
): JupyterMessage {
  return {
    channel,
    header: {
      msg_id: newMsgId(),
      msg_type,
      session,
      username: "",
      date: new Date().toISOString(),
      version: PROTOCOL_VERSION,
    },
    parent_header: {},
    metadata,
    content,
  };
}

/**
 * Runs a cell's code: the cell id goes in `metadata.cellId` (what JupyterLab sends),
 * which the bridge keeps for the execution. `stop_on_error` makes the kernel abort the requests queued behind a
 * failing one, as "Run all" expects.
 */
export function executeRequest(session: string, cellId: string, code: string): JupyterMessage {
  return message(
    session,
    "shell",
    "execute_request",
    { code, silent: false, store_history: true, user_expressions: {}, allow_stdin: false, stop_on_error: true },
    { cellId },
  );
}

/**
 * "Keep running": runs nothing, says nothing and leaves the execution count alone, but it is an `execute_request`,
 * which is what the idle rule counts. It names no cell.
 */
export const keepRunningRequest = (session: string) =>
  message(session, "shell", "execute_request", {
    code: "",
    silent: true,
    store_history: false,
    user_expressions: {},
    allow_stdin: false,
    stop_on_error: false,
  });

/**
 * Asks the kernel about itself on the shell channel, which it answers in order: its answer says that every request
 * sent before this one has ended.
 */
export const kernelInfoRequest = (session: string) => message(session, "shell", "kernel_info_request", {});

/** Interrupt is a Jupyter message; the bridge sends `SIGINT` to the kernel process. */
export const interruptRequest = (session: string) => message(session, "control", "interrupt_request", {});

/** Restart in place: the bridge restarts the kernel process in the same sandbox. */
export const restartRequest = (session: string) => message(session, "control", "shutdown_request", { restart: true });

/** An execution the page shows and the highest number it shows of it, named in a replay request. */
export interface ShownExecution {
  cell_id: string;
  execution: string;
  seq: number;
}

/**
 * The replay request (**the console's proposal**): sent once on each socket,
 * after the ticket and after the page has read the stored outputs. The relay forwards nothing before it; it answers
 * `krishiv_replay_reply`, then the replayed messages, then the live ones.
 */
export const replayRequest = (session: string, executions: ShownExecution[]) =>
  message(session, "control", "krishiv_replay_request", { executions });

/** A row of the replay answer's cell table: a cell's latest started execution and the bridge's acked number of it. */
export interface CellTableRow {
  cell_id: string;
  execution: string;
  kernel_no: number;
  exec_no: number;
  /** `null`: the bridge has no acked number for it (nothing of it is stored yet). */
  acked_seq: number | null;
}

/** The replay answer's content: the cell table and the messages the cap dropped, per execution. */
export interface ReplayReply {
  cells: CellTableRow[];
  lost: { cell_id: string; execution: string; count: number }[];
}

/** Reads a `krishiv_replay_reply`'s content; rows that are not whole are left out. */
export function replayReply(content: Record<string, unknown>): ReplayReply {
  const rows = Array.isArray(content.cells) ? content.cells : [];
  const lost = Array.isArray(content.lost) ? content.lost : [];
  return {
    cells: rows.filter(
      (r): r is CellTableRow =>
        isRecord(r) &&
        typeof r.cell_id === "string" &&
        typeof r.execution === "string" &&
        typeof r.kernel_no === "number" &&
        typeof r.exec_no === "number" &&
        (r.acked_seq === null || typeof r.acked_seq === "number"),
    ),
    lost: lost.filter(
      (r): r is ReplayReply["lost"][number] =>
        isRecord(r) && typeof r.cell_id === "string" && typeof r.execution === "string" && typeof r.count === "number",
    ),
  };
}

/** The text frame that carries a ticket (**the console's proposal**): the first frame, and again every 45 s. */
export const ticketFrame = (ticket: string): string => JSON.stringify({ ticket });
