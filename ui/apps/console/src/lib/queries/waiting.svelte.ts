// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
import { NO_KEYS, splitNew, withKeys, type Keyed } from "#lib/queries/waiting.ts";

/** The rows of one list, split as `splitNew` does. Made while a component starts. */
export class NewRows<T extends Keyed> {
  // `list` names the list the keys belong to: other filters are another list, shown whole.
  #known = $state.raw<{ list: string; keys: ReadonlySet<string> }>({ list: "", keys: NO_KEYS });
  readonly #read: () => { list: string; rows: readonly T[]; current: boolean };
  readonly #keys = $derived.by(() => (this.#known.list === this.#read().list ? this.#known.keys : NO_KEYS));
  readonly #split = $derived.by(() => splitNew(this.#read().rows, this.#keys));

  /** `current` is false while the rows are still those of the list before (kept until the new ones are read). */
  constructor(read: () => { list: string; rows: readonly T[]; current: boolean }) {
    this.#read = read;
    $effect(() => {
      if (this.#read().current) this.show(this.#split.shown);
    });
  }

  get shown(): T[] {
    return this.#split.shown;
  }

  get waiting(): T[] {
    return this.#split.waiting;
  }

  /** Shows these rows from now on: the waiting ones when asked for, or one the person's own action moves here. */
  show(rows: readonly Keyed[]) {
    const { list } = this.#read();
    const keys = withKeys(this.#keys, rows);
    if (this.#known.list !== list || keys !== this.#keys) this.#known = { list, keys };
  }
}
