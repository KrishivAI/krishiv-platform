// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The console's addresses name a workspace (`/w/acme`); the server's routes take only its id so far and answer 404
// to a name. Until they take both, the client puts the id in a request's path here.

/** A workspace as the list answers it. */
export type Named = { readonly id: string; readonly name: string };

/** A workspace's id: `ws_` and a TypeID's 26 characters. A name of another form is looked up. */
const ID = /^ws_[0-7][0-9a-hjkmnp-tv-z]{25}$/;

/** Whether this is an id, and not a name still to be looked up. */
export const isWorkspaceId = (ws: string): boolean => ID.test(ws);

/** The workspace's segment of an API path, up to the next `/` or the `:` of a verb (`{ws}:restore`). */
const SEGMENT = /^(\/api\/v1\/(?:w|org\/workspaces)\/)([^/:?#]+)/;

/** Whose a name is by the last list, and when it was first seen to be. */
export type Held = { readonly id: string; readonly since: number };

/** A list this old is read again after a 404: the name may be another workspace's by now. */
const STALE_MS = 30_000;

/** The ids of the workspaces the person may see, by name: read once, and again when a name is missing. */
export class WorkspaceIds {
  #read: () => Promise<readonly Named[]>;
  #now: () => number;
  #names: Promise<ReadonlyMap<string, string>> | undefined;
  #readAt = 0;
  /** The last list that was read, also when it is to be read again: each name's id, and since when it was seen so. */
  #last: ReadonlyMap<string, Held> = new Map();

  constructor(read: () => Promise<readonly Named[]>, now: () => number = Date.now) {
    this.#read = read;
    this.#now = now;
  }

  /**
   * The id of `ws`, a name or an id. A name the list does not have comes back as it is, and the server answers it
   * with its 404; a list that cannot be read throws its own error.
   */
  async idOf(ws: string): Promise<string> {
    if (isWorkspaceId(ws)) return ws;
    const held = this.#names;
    const id = (await this.#list()).get(ws);
    if (id !== undefined || held === undefined) return id ?? ws;
    // Not in the list held from before: it may be new. Requests that miss together share one read.
    if (this.#names === held) this.forget();
    return (await this.#list()).get(ws) ?? ws;
  }

  /** `path` with the workspace's id in place of its name; a path outside a workspace as it is. */
  async inPath(path: string): Promise<string> {
    const match = SEGMENT.exec(path);
    if (!match) return path;
    const [found = "", before = "", segment = ""] = match;
    return before + encodeURIComponent(await this.idOf(decodeURIComponent(segment))) + path.slice(found.length);
  }

  /** Whose `ws` is by the last list that was read, without asking: requests by this name went to that workspace, except
   *  those from before `since`. An id is its own. */
  held(ws: string): Held | undefined {
    return isWorkspaceId(ws) ? { id: ws, since: 0 } : this.#last.get(ws);
  }

  /** The next name is looked up anew: the session ended, or a workspace was made, renamed or deleted. */
  forget(): void {
    this.#names = undefined;
  }

  /** A request inside a workspace was answered 404. */
  notFound(): void {
    if (this.#now() - this.#readAt >= STALE_MS) this.forget();
  }

  #list(): Promise<ReadonlyMap<string, string>> {
    if (this.#names) return this.#names;
    this.#readAt = this.#now();
    const names = this.#read().then((items) => {
      const [before, now] = [this.#last, this.#now()];
      const since = (w: Named) => (before.get(w.name)?.id === w.id ? before.get(w.name)?.since : undefined) ?? now;
      this.#last = new Map(items.map((w) => [w.name, { id: w.id, since: since(w) }]));
      return new Map(items.map((w) => [w.name, w.id]));
    });
    this.#names = names;
    // A failed read is not kept; its callers get the error.
    names.catch(() => {
      if (this.#names === names) this.forget();
    });
    return names;
  }
}
