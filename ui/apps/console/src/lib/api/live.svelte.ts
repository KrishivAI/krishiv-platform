// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The frame's side of the stream: pages say which topics they want (`watch`), the frame holds one stream for its
// root with the union of them, and an event invalidates the queries of its subject. No topic, no stream.
import type { QueryClient } from "@tanstack/svelte-query";
import { getContext, setContext } from "svelte";
import { EventStream, type StreamState } from "./events";
import { workspaceIds } from "./client";
import { refreshedBy } from "#lib/frame-query.ts";

export class Live {
  state = $state<StreamState>("closed");
  #client: QueryClient;
  #base: string;
  #keyRoot: readonly string[];
  #onUnauthenticated: () => void;
  // eslint-disable-next-line svelte/prefer-svelte-reactivity -- not reactive state: a reference count
  #topics = new Map<string, number>();
  #stream: EventStream | undefined;
  #pending = false;
  #visibility = () => this.#stream?.visibility(document.visibilityState === "visible");

  /** `base` is the root's stream path (`/api/v1/w/{ws}/events`); `keyRoot` the first parts of its query keys. */
  constructor(client: QueryClient, base: string, keyRoot: readonly string[], onUnauthenticated: () => void) {
    this.#client = client;
    this.#base = base;
    this.#keyRoot = keyRoot;
    this.#onUnauthenticated = onUnauthenticated;
    document.addEventListener("visibilitychange", this.#visibility);
  }

  /** Adds a page's topics; the returned function removes them again (call it when the page goes). */
  watch(topics: readonly string[]): () => void {
    for (const t of topics) this.#topics.set(t, (this.#topics.get(t) ?? 0) + 1);
    this.#reopen();
    return () => {
      for (const t of topics) {
        const n = (this.#topics.get(t) ?? 1) - 1;
        if (n === 0) this.#topics.delete(t);
        else this.#topics.set(t, n);
      }
      this.#reopen();
    };
  }

  destroy(): void {
    document.removeEventListener("visibilitychange", this.#visibility);
    this.#stream?.stop();
    this.#stream = undefined;
  }

  #reopen(): void {
    if (this.#pending) return;
    this.#pending = true;
    queueMicrotask(() => {
      this.#pending = false;
      // The server does not serve this root's stream: a page's other topics would get the same 404.
      if (this.state === "unserved") return;
      this.#stream?.stop();
      this.#stream = undefined;
      if (this.#topics.size === 0) return;
      const topics = [...this.#topics.keys()].sort().join(",");
      const stream = new EventStream({
        path: `${this.#base}?topics=${encodeURIComponent(topics)}`,
        onEvent: (e) => {
          // Before the queries below ask again: a rename frees the old name for another workspace.
          if (e.subject?.type === "workspace") workspaceIds.forget();
          if (e.type === "workspace.renamed") {
            // Everything held under this root, and the open stream, belong to the workspace that had the name.
            void this.#client.invalidateQueries({ queryKey: [...this.#keyRoot] });
            this.#reopen();
            return;
          }
          for (const filter of refreshedBy(e, this.#keyRoot)) void this.#client.invalidateQueries(filter);
        },
        onReload: () => {
          workspaceIds.forget(); // the events that were missed may have had a rename
          void this.#client.invalidateQueries({ queryKey: [...this.#keyRoot] });
        },
        onResume: () => void this.#client.refetchQueries({ queryKey: [...this.#keyRoot], stale: true, type: "active" }),
        onState: (s) => (this.state = s),
        onUnauthenticated: this.#onUnauthenticated,
      });
      this.#stream = stream;
      stream.start();
    });
  }
}

const LIVE = Symbol("live");

/** The workspace layout provides its stream; a page calls `getLive()?.watch([...])` in an effect. */
export function setLive(live: Live): void {
  setContext(LIVE, live);
}

export function getLive(): Live | undefined {
  return getContext<Live | undefined>(LIVE);
}
