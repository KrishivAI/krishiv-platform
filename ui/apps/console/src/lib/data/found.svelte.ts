// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Data page reads many lists side by side, one for each schema. Each of them says here how far it is, so that the
// page can wait for all of them and knows when there is no table at all.
import { untrack } from "svelte";

export interface Found {
  readonly waiting: boolean;
  /** Tables it shows. */
  readonly tables: number;
  /** What else somebody made: a schema, a function, a volume. The tree is the way to it. */
  readonly others?: number;
  readonly failed?: boolean;
  /** Something of it is still to be read, on a click. */
  readonly more?: boolean;
}

export class Tally {
  // A record, not a SvelteMap: that one would be loaded with every page of the console, as its module is shared.
  #parts = $state.raw<Readonly<Record<string, Found>>>({});

  readonly waiting = $derived.by(() => Object.values(this.#parts).some((p) => p.waiting));
  readonly tables = $derived.by(() => Object.values(this.#parts).reduce((n, p) => n + p.tables, 0));
  readonly others = $derived.by(() => Object.values(this.#parts).reduce((n, p) => n + (p.others ?? 0), 0));
  readonly failed = $derived.by(() => Object.values(this.#parts).some((p) => p.failed));
  readonly more = $derived.by(() => Object.values(this.#parts).some((p) => p.more));

  /** Called by a list while it is on the page. */
  follow(id: string, now: () => Found): void {
    $effect(() => {
      const part = now();
      untrack(() => (this.#parts = { ...this.#parts, [id]: part }));
    });
    $effect(() => () => {
      this.#parts = Object.fromEntries(Object.entries(this.#parts).filter(([other]) => other !== id));
    });
  }
}
