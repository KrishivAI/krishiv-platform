// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The page's socket to one kernel through the relay:
// `wss://<console origin>/k/{kernel id}/channels` with Jupyter's subprotocol, the ticket as the first frame (never in
// the address, never a cookie) and a fresh one every 45 s; on each socket the page reads the stored outputs first and
// then asks replay; a dropped socket reconnects on its own. The relay closes with an error code as the reason
// (`KRISHIV_KERNEL_GONE`). No DOM; the socket and the timers are passed in by tests.
import { dataPlaneSocket } from "#lib/api/data-plane.ts";
import {
  decodeMessage,
  encodeMessage,
  replayReply,
  replayRequest,
  SUBPROTOCOL,
  ticketFrame,
  type JupyterMessage,
  type ReplayReply,
  type ShownExecution,
} from "./wire.ts";

/** The part of a browser `WebSocket` the connection uses. */
export interface SocketLike {
  binaryType: BinaryType;
  readonly readyState: number;
  send(data: string | ArrayBuffer): void;
  close(code?: number, reason?: string): void;
  onopen: ((ev: Event) => unknown) | null;
  onmessage: ((ev: MessageEvent) => unknown) | null;
  onclose: ((ev: CloseEvent) => unknown) | null;
  onerror: ((ev: Event) => unknown) | null;
}

/** The ticket is renewed on the open socket this often (a ticket lives 60 s). */
export const RENEW_MS = 45_000;
/** Waits between reconnect attempts; the last one repeats. */
export const BACKOFF_MS = [1_000, 2_000, 4_000, 8_000, 15_000, 30_000] as const;

/** The relay's close reason when the kernel is gone (stopped, crashed, an old id). */
export const KERNEL_GONE = "KRISHIV_KERNEL_GONE";

export type ConnectionState =
  /** Opening, sending the ticket, reading the stored outputs, waiting for the replay answer. */
  | { kind: "connecting" }
  | { kind: "open" }
  /** The socket dropped; the next attempt is at `at` (ms since the epoch). */
  | { kind: "reconnecting"; at: number; attempt: number; why?: unknown }
  /** The kernel is gone: the page offers a new kernel. */
  | { kind: "gone" }
  | { kind: "closed" };

export interface ConnectionOptions {
  /** The socket's address, `/k/{kernel id}/channels` on the console's origin. */
  url: string;
  /** A fresh `run` ticket naming the kernel; a rejection with `gone` true ends the connection. */
  ticket: () => Promise<string>;
  /** Before each replay request: reads the stored outputs and answers what the page now shows. */
  shown: () => Promise<ShownExecution[]>;
  onReplay: (reply: ReplayReply) => void;
  /** Every message after the replay answer: `replayed` while the relay is still sending what it held. */
  onMessage: (msg: JupyterMessage) => void;
  onState: (state: ConnectionState) => void;
  /** Whether a failed ticket means the kernel is gone (a 404 or 410 on the ticket request). */
  isGone?: (e: unknown) => boolean;
  open?: (url: string, protocol: string) => SocketLike;
  now?: () => number;
}

/** The console origin's `ws:` or `wss:` address of a relay path. */
export function socketUrl(path: string, location: Pick<Location, "protocol" | "host"> = globalThis.location): string {
  return `${location.protocol === "https:" ? "wss" : "ws"}://${location.host}${path}`;
}

export class KernelConnection {
  #o: ConnectionOptions;
  #socket: SocketLike | undefined;
  #renew: ReturnType<typeof setInterval> | undefined;
  #retry: ReturnType<typeof setTimeout> | undefined;
  #attempt = 0;
  #ended = false;
  /** The replay answer came on the current socket: messages pass to the page, sends go out. */
  #ready = false;
  /** Messages the page sent while the socket was not ready, sent in order once it is. */
  #queue: JupyterMessage[] = [];
  #session: string;

  constructor(options: ConnectionOptions, session: string) {
    this.#o = options;
    this.#session = session;
  }

  /** Opens the socket (once; reconnects follow by themselves). */
  start(): void {
    this.#connect();
  }

  /** Sends a message now, or once the socket is back and replayed. */
  send(msg: JupyterMessage): void {
    if (this.#ended) return;
    if (this.#ready && this.#socket?.readyState === 1) this.#socket.send(encodeMessage(msg));
    else this.#queue.push(msg);
  }

  /** Whether a message still waits for the socket: the kernel has not seen it. */
  waits(msgId: string): boolean {
    return this.#queue.some((m) => m.header.msg_id === msgId);
  }

  /** Takes a message back that still waits for the socket; false when it was sent, so the kernel may have it. */
  unsend(msgId: string): boolean {
    const i = this.#queue.findIndex((m) => m.header.msg_id === msgId);
    if (i < 0) return false;
    this.#queue.splice(i, 1);
    return true;
  }

  /** Reconnects now (a "Reconnect" button), dropping the wait. */
  retryNow(): void {
    if (this.#ended || this.#socket) return;
    clearTimeout(this.#retry);
    this.#connect();
  }

  /** Closes for good: the page goes, or the kernel was stopped. */
  close(): void {
    if (this.#ended) return;
    this.#ended = true;
    this.#teardown();
    this.#o.onState({ kind: "closed" });
  }

  #teardown(): void {
    clearInterval(this.#renew);
    clearTimeout(this.#retry);
    this.#ready = false;
    const s = this.#socket;
    this.#socket = undefined;
    if (s) {
      s.onopen = s.onmessage = s.onclose = s.onerror = null;
      if (s.readyState <= 1) s.close(1000);
    }
  }

  #gone(): void {
    if (this.#ended) return;
    this.#ended = true;
    this.#teardown();
    this.#queue = [];
    this.#o.onState({ kind: "gone" });
  }

  #connect(): void {
    if (this.#ended) return;
    this.#o.onState({ kind: "connecting" });
    let socket: SocketLike;
    try {
      socket = (this.#o.open ?? dataPlaneSocket)(this.#o.url, SUBPROTOCOL);
    } catch (e) {
      this.#dropped(e);
      return;
    }
    socket.binaryType = "arraybuffer";
    this.#socket = socket;
    this.#ready = false;
    socket.onopen = () => void this.#opened(socket);
    socket.onmessage = (ev) => this.#received(socket, ev);
    socket.onclose = (ev) => {
      if (this.#socket !== socket) return;
      this.#socket = undefined;
      if (ev.reason === KERNEL_GONE) this.#gone();
      else this.#dropped(ev.reason || undefined);
    };
  }

  async #opened(socket: SocketLike): Promise<void> {
    try {
      // The ticket first (the relay closes a socket with no valid ticket after 5 s), then the page's own read of
      // the stored outputs, then the replay request naming what it shows.
      socket.send(ticketFrame(await this.#o.ticket()));
      const shown = await this.#o.shown();
      if (this.#socket !== socket) return;
      socket.send(encodeMessage(replayRequest(this.#session, shown)));
    } catch (e) {
      if (this.#socket !== socket) return;
      if (this.#o.isGone?.(e)) this.#gone();
      else {
        this.#socket = undefined;
        socket.onclose = null;
        socket.close(1000);
        this.#dropped(e);
      }
      return;
    }
    clearInterval(this.#renew);
    this.#renew = setInterval(() => {
      void this.#o.ticket().then(
        (t) => {
          if (this.#socket === socket && socket.readyState === 1) socket.send(ticketFrame(t));
        },
        (e) => {
          // A refused renewal: the relay closes the socket at the old ticket's expiry; a gone kernel ends here.
          if (this.#o.isGone?.(e)) this.#gone();
        },
      );
    }, RENEW_MS);
  }

  #received(socket: SocketLike, ev: MessageEvent): void {
    if (this.#socket !== socket || !(ev.data instanceof ArrayBuffer)) return;
    const msg = decodeMessage(ev.data);
    if (!msg) return;
    if (!this.#ready) {
      if (msg.header.msg_type !== "krishiv_replay_reply") return;
      this.#ready = true;
      this.#attempt = 0;
      this.#o.onReplay(replayReply(msg.content));
      this.#o.onState({ kind: "open" });
      const queued = this.#queue;
      this.#queue = [];
      for (const m of queued) socket.send(encodeMessage(m));
      return;
    }
    this.#o.onMessage(msg);
  }

  #dropped(why: unknown): void {
    if (this.#ended) return;
    clearInterval(this.#renew);
    this.#ready = false;
    const wait = BACKOFF_MS[Math.min(this.#attempt, BACKOFF_MS.length - 1)] as number;
    this.#attempt++;
    this.#o.onState({ kind: "reconnecting", at: (this.#o.now ?? Date.now)() + wait, attempt: this.#attempt, why });
    this.#retry = setTimeout(() => this.#connect(), wait);
  }
}
