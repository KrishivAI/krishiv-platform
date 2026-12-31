// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// The Data page reads many lists side by side, one for each schema. Each of them says here how far it is, so that the
// page can wait for all of them and knows when there is no table at all.
import { SvelteMap } from "svelte/reactivity";

export interface Found {
  readonly waiting: boolean;
  /** Tables it shows. */
  readonly tables: number;
  readonly failed?: boolean;
  /** Something of it is still to be read, on a click. */
  readonly more?: boolean;
}

export class Tally {
  #parts = new SvelteMap<string, Found>();

  readonly waiting = $derived.by(() => [...this.#parts.values()].some((p) => p.waiting));
  readonly tables = $derived.by(() => [...this.#parts.values()].reduce((n, p) => n + p.tables, 0));
  readonly failed = $derived.by(() => [...this.#parts.values()].some((p) => p.failed));
  readonly more = $derived.by(() => [...this.#parts.values()].some((p) => p.more));

  /** Called by a list while it is on the page. */
  follow(id: string, now: () => Found): void {
    $effect(() => {
      this.#parts.set(id, now());
    });
    $effect(() => () => void this.#parts.delete(id));
  }
}
