// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The one module that reads a stream of server-sent events. It uses `fetch`, not `EventSource`: that one cannot send
// the CSRF header, hides the error object of a refusal and starts again by itself. Apart from client.ts: every page
// loads that module, and only a log that is open needs this one.
import { toApiError, workspaceIds } from "./client.ts";

export type StreamEvent = { event: string; id?: string; data: string };

type Options = {
  /** The id of the last event that was read: the stream goes on after it. */
  lastId?: string;
  signal?: AbortSignal;
  fetch?: typeof globalThis.fetch;
};

/** The events in a stream's text, which comes in pieces that may end anywhere, also between CR and LF. */
export class EventParser {
  #rest = "";
  #event = "";
  #id: string | undefined;
  #data: string[] = [];

  /** The events that `text` completes. */
  push(text: string): StreamEvent[] {
    let all = this.#rest + text;
    // A CR at the end may be the first half of CRLF: it waits for the next piece.
    const held = all.endsWith("\r") ? "\r" : "";
    if (held) all = all.slice(0, -1);
    const lines = all.split(/\r\n|\r|\n/);
    this.#rest = (lines.pop() ?? "") + held;
    const out: StreamEvent[] = [];
    for (const line of lines) {
      if (line === "") {
        if (this.#data.length > 0) {
          const id = this.#id === undefined ? {} : { id: this.#id };
          out.push({ event: this.#event || "message", ...id, data: this.#data.join("\n") });
        }
        this.#event = "";
        this.#id = undefined;
        this.#data = [];
        continue;
      }
      const colon = line.indexOf(":");
      if (colon === 0) continue; // A comment: the server's keep-alive.
      const field = colon < 0 ? line : line.slice(0, colon);
      const value = colon < 0 ? "" : line.slice(colon + 1).replace(/^ /, "");
      if (field === "event") this.#event = value;
      else if (field === "id") this.#id = value;
      else if (field === "data") this.#data.push(value);
    }
    return out;
  }
}

/**
 * The events of `path` (with its query, the workspace by its name or id), those that came together in one list; the
 * first list is empty and says that the stream is open. It ends
 * when the server ends the stream or the connection is lost; a refusal is an `ApiError`. Ending the loop, or
 * `signal`, closes the connection.
 */
export async function* events(path: string, options: Options = {}): AsyncGenerator<StreamEvent[]> {
  const url = new URL(path, globalThis.location?.origin);
  url.pathname = await workspaceIds.inPath(url.pathname);
  const headers = new Headers({ Accept: "text/event-stream", "X-Krishiv-Csrf": "1" });
  if (options.lastId !== undefined) headers.set("Last-Event-ID", options.lastId);
  const request = new Request(url, {
    headers,
    credentials: "same-origin",
    cache: "no-store",
    signal: options.signal ?? null,
  });
  const response = await (options.fetch ?? globalThis.fetch)(request);
  if (!response.ok) {
    if (response.status === 401) workspaceIds.forget();
    throw await toApiError(response);
  }
  const reader = response.body?.getReader();
  if (!reader) return;
  const text = new TextDecoder();
  const parser = new EventParser();
  try {
    yield [];
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      const found = parser.push(text.decode(value, { stream: true }));
      if (found.length > 0) yield found;
    }
  } finally {
    // An error here is the connection's, which is over either way.
    await reader.cancel().catch(() => undefined);
  }
}
