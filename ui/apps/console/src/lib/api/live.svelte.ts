// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// How an open page stays current: it says which changes it shows (`watch`), and the frame reads those queries again
// every half minute. The server has no event stream, so nothing tells the console of a change sooner; what must move
// faster (a running statement, live queries) has a shorter interval of its own on its query.
import type { QueryClient } from "@tanstack/svelte-query";
import { getContext, setContext } from "svelte";
import { workspaceIds } from "./client";
import { refreshedBy } from "#lib/frame-query.ts";

/** How often a visible page reads again what it watches. */
export const WATCH_POLL_MS = 30_000;

export class Live {
  #client: QueryClient;
  #keyRoot: readonly string[];
  // Plain data: no view reads it.
  // eslint-disable-next-line svelte/prefer-svelte-reactivity
  #topics = new Map<string, number>();
  #timer: ReturnType<typeof setInterval> | undefined;
  /** The id this frame's workspace name led to at the last look; `undefined` before the first. */
  #wsId: string | undefined;

  /** `keyRoot`: the first parts of the query keys of this frame's area. */
  constructor(client: QueryClient, keyRoot: readonly string[]) {
    this.#client = client;
    this.#keyRoot = keyRoot;
  }

  /**
   * Adds a page's topics; the returned function removes them again (call it when the page goes). The timer runs on
   * until the frame goes: an effect that only starts its watch anew, as it does when its query turns stale, must not
   * put the next read off.
   */
  watch(topics: readonly string[]): () => void {
    for (const t of topics) this.#topics.set(t, (this.#topics.get(t) ?? 0) + 1);
    // The id to compare the next look with: a rename before the first tick is caught too.
    if (this.#wsId === undefined && topics.some(isWorkspaceTopic)) void this.#lookUpId();
    this.#timer ??= setInterval(() => this.#read(), WATCH_POLL_MS);
    return () => {
      for (const t of topics) {
        const n = (this.#topics.get(t) ?? 1) - 1;
        if (n === 0) this.#topics.delete(t);
        else this.#topics.set(t, n);
      }
    };
  }

  /** Ends the reads; the frame calls it when it goes. */
  destroy(): void {
    clearInterval(this.#timer);
    this.#timer = undefined;
  }

  #read(): void {
    // A hidden tab asks nothing; when it is shown again the queries read themselves, as they are stale by then.
    if (document.visibilityState !== "visible") return;
    const topics = [...this.#topics.keys()];
    // Before the queries ask again: a rename frees the old name for another workspace. A page that watches a
    // `workspace.*` topic (settings watches `workspace.renamed`) so resolves the name once a tick, every
    // WATCH_POLL_MS: one small read, accepted for 0.2, until the server pushes the rename.
    if (topics.some(isWorkspaceTopic)) {
      workspaceIds.forget();
      void this.#lookUpId();
    }
    const filters = topics.flatMap((t) => refreshedBy(t, this.#keyRoot));
    const seen: string[] = [];
    for (const filter of filters) {
      const id = JSON.stringify(filter);
      if (seen.includes(id)) continue;
      seen.push(id);
      // A read still on its way is left alone: a slow server is not asked twice.
      void this.#client.invalidateQueries(filter, { cancelRefetch: false });
    }
  }

  /**
   * Looks up which workspace the frame's name leads to now. When it is another one (the workspace was renamed and
   * the name taken by another, or deleted), everything held under the root was the old workspace's and is read again.
   */
  async #lookUpId(): Promise<void> {
    const [area, ws] = this.#keyRoot;
    if (area !== "w" || ws === undefined || this.#keyRoot.length !== 2) return;
    let id: string;
    try {
      id = await workspaceIds.idOf(ws);
    } catch {
      return; // The list could not be read; the next tick looks again.
    }
    const before = this.#wsId;
    this.#wsId = id;
    if (before !== undefined && before !== id) void this.#client.invalidateQueries({ queryKey: [...this.#keyRoot] });
  }
}

/** A topic about a workspace itself, such as `workspace.renamed`: one that can give its name to another. */
function isWorkspaceTopic(topic: string): boolean {
  return topic.startsWith("workspace.");
}

const LIVE = Symbol("live");

/** The frame provides it; a page calls `getLive()?.watch([...])` in an effect. */
export function setLive(live: Live): void {
  setContext(LIVE, live);
}

export function getLive(): Live | undefined {
  return getContext<Live | undefined>(LIVE);
}
