// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
// The one module that owns the live stream: one stream per root, opened only by the root the page is under. Each
// message is an event of TA4.10 whose SSE id is its position, so a reconnect sends `Last-Event-ID` and continues
// without a gap; the stream's `reload` answer (older than the outbox keeps) means "fetch the page again". A tab
// hidden for a minute closes its stream and, shown again, reconnects and refetches what is stale. A drop shows
// "Reconnecting"; after 30 s pages poll while it keeps trying.
import { ApiError, openStream } from "./client";

/** An event of TA4.10, as much of it as the console reads. */
export type LiveEvent = {
  id: string;
  type: string;
  subject?: { type: string; id: string };
  workspace_id?: string;
  data?: unknown;
};

/** `unserved`: the server answered the stream `404` or `405` (it does not serve events yet, as 0.1): no retry, no
 * "Reconnecting" strip; pages read on their own. */
export type StreamState = "connecting" | "live" | "reconnecting" | "polling" | "closed" | "unserved";

type Message = { id?: string; event?: string; data: string };

/** The text/event-stream format, fed by chunks. */
export class SseParser {
  #buffer = "";
  #data: string[] = [];
  #event: string | undefined;
  #id: string | undefined;

  push(chunk: string): Message[] {
    this.#buffer += chunk;
    const out: Message[] = [];
    for (;;) {
      const end = this.#buffer.search(/\r\n|\r|\n/);
      // A `\r` that ends the chunk may be half of a `\r\n`: wait for the next chunk (an unfinished message at the
      // stream's end is dropped anyway).
      if (end < 0 || (end === this.#buffer.length - 1 && this.#buffer[end] === "\r")) break;
      const line = this.#buffer.slice(0, end);
      this.#buffer = this.#buffer.slice(end + (this.#buffer.startsWith("\r\n", end) ? 2 : 1));
      if (line === "") {
        if (this.#data.length > 0 || this.#event)
          out.push({ id: this.#id, event: this.#event, data: this.#data.join("\n") });
        this.#data = [];
        this.#event = undefined;
        this.#id = undefined;
        continue;
      }
      if (line.startsWith(":")) continue;
      const colon = line.indexOf(":");
      const field = colon < 0 ? line : line.slice(0, colon);
      let value = colon < 0 ? "" : line.slice(colon + 1);
      if (value.startsWith(" ")) value = value.slice(1);
      if (field === "data") this.#data.push(value);
      else if (field === "event") this.#event = value;
      else if (field === "id" && !value.includes("\0")) this.#id = value;
    }
    return out;
  }
}

export type StreamOptions = {
  /** The root's stream path with its topics, e.g. `/api/v1/w/acme/events?topics=compute.state`. */
  path: string;
  onEvent: (event: LiveEvent) => void;
  /** The stream answered `reload`: the page's queries are refetched. */
  onReload: () => void;
  /** Shown again after the stream was closed for being hidden: refetch what is stale. */
  onResume: () => void;
  onState: (state: StreamState) => void;
  /** A `401` on the stream: the session ended. */
  onUnauthenticated: () => void;
  open?: typeof openStream;
};

const HIDDEN_CLOSE_MS = 60_000;
const POLL_AFTER_MS = 30_000;
const MAX_BACKOFF_MS = 15_000;

export class EventStream {
  #options: StreamOptions;
  #open: typeof openStream;
  #abort: AbortController | undefined;
  #lastEventId: string | undefined;
  #retry: ReturnType<typeof setTimeout> | undefined;
  #hide: ReturnType<typeof setTimeout> | undefined;
  #downSince: number | undefined;
  #attempt = 0;
  #stopped = true;
  #closedHidden = false;

  constructor(options: StreamOptions) {
    this.#options = options;
    this.#open = options.open ?? openStream;
  }

  start(): void {
    if (!this.#stopped) return;
    this.#stopped = false;
    void this.#connect();
  }

  stop(): void {
    this.#stopped = true;
    this.#closedHidden = false;
    this.#close();
    clearTimeout(this.#hide);
    this.#options.onState("closed");
  }

  /** The page's visibility changed (`document.visibilityState`). */
  visibility(visible: boolean): void {
    if (this.#stopped && !this.#closedHidden) return;
    if (!visible) {
      clearTimeout(this.#hide);
      this.#hide = setTimeout(() => {
        this.#close();
        this.#stopped = true;
        this.#closedHidden = true;
        this.#options.onState("closed");
      }, HIDDEN_CLOSE_MS);
      return;
    }
    clearTimeout(this.#hide);
    if (this.#closedHidden) {
      this.#closedHidden = false;
      this.#stopped = false;
      this.#options.onResume();
      void this.#connect();
    }
  }

  #close(): void {
    clearTimeout(this.#retry);
    this.#abort?.abort();
    this.#abort = undefined;
  }

  async #connect(): Promise<void> {
    this.#close();
    const abort = new AbortController();
    this.#abort = abort;
    if (this.#downSince === undefined) this.#options.onState("connecting");
    try {
      const body = await this.#open(this.#options.path, { signal: abort.signal, lastEventId: this.#lastEventId });
      this.#attempt = 0;
      this.#downSince = undefined;
      this.#options.onState("live");
      const reader = body.getReader();
      const decoder = new TextDecoder();
      const parser = new SseParser();
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        for (const message of parser.push(decoder.decode(value, { stream: true }))) this.#dispatch(message);
      }
    } catch (error) {
      if (abort.signal.aborted) return;
      if (error instanceof ApiError && error.status === 401) {
        this.stop();
        this.#options.onUnauthenticated();
        return;
      }
      if (error instanceof ApiError && (error.status === 404 || error.status === 405)) {
        this.#stopped = true;
        this.#closedHidden = false;
        this.#close();
        this.#options.onState("unserved");
        return;
      }
    }
    if (abort.signal.aborted || this.#stopped) return;
    this.#scheduleRetry();
  }

  #dispatch(message: Message): void {
    if (message.id !== undefined) this.#lastEventId = message.id;
    if (message.event === "reload") {
      this.#lastEventId = undefined;
      this.#options.onReload();
      return;
    }
    let event: unknown;
    try {
      event = JSON.parse(message.data);
    } catch {
      return; // not an event of TA4.10; a newer server's message this console does not read
    }
    if (typeof event === "object" && event !== null && typeof (event as LiveEvent).type === "string")
      this.#options.onEvent(event as LiveEvent);
  }

  #scheduleRetry(): void {
    const now = Date.now();
    this.#downSince ??= now;
    this.#options.onState(now - this.#downSince >= POLL_AFTER_MS ? "polling" : "reconnecting");
    const delay = Math.min(1000 * 2 ** this.#attempt, MAX_BACKOFF_MS);
    this.#attempt++;
    this.#retry = setTimeout(() => void this.#connect(), delay);
  }
}
