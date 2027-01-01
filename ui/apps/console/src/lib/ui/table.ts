// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
// What the data table decides without drawing: the sort in the address, the order of the rows, and which columns show.
// `DataTable.svelte` draws it.
import type { Snippet } from "svelte";

/** What a row is sorted by in one column. Nothing (`undefined`, `null`, `""`, not a number) always stands last. */
export type SortValue = string | number | null | undefined;

export interface Column<T> {
  /** Stable and unique in the table: it stands in the address and in the stored choice. */
  readonly id: string;
  /** The header, in the person's language. */
  readonly name: string;
  /** Makes the column sortable when all rows are loaded. */
  readonly value?: (row: T) => SortValue;
  /**
   * The server can sort by this column. One such column makes the whole table one that the server sorts: the page reads
   * the sort with `parseSort` and puts it into its request.
   */
  readonly serverSort?: boolean;
  /** The first press sorts from high to low: dates and amounts. */
  readonly highFirst?: boolean;
  /** `always`: cannot be hidden (the name, and what is wrong now). `optional`: hidden until chosen. */
  readonly show?: "always" | "optional";
}

/** A column with what its cells show: `text`, or `cell` for more than text. */
export interface TableColumn<T> extends Column<T> {
  readonly text?: (row: T) => string | undefined;
  readonly cell?: Snippet<[T]>;
  /** `lead`: the name, first on a phone. `state`: beside the name there. `num` and `data` use the data font. */
  readonly kind?: "lead" | "state" | "num" | "data";
  /** On the `lead` column: where a press anywhere on the row goes. Already resolved. */
  readonly href?: (row: T) => string | undefined;
  /** Only from 1280 px on, unless the person chose it. */
  readonly wide?: boolean;
}

export interface TableList<T> {
  /** Nothing until the first read has ended. The old rows stay here while new ones load. */
  readonly rows: readonly T[] | undefined;
  /** Every row is here; false for a list read a page at a time. */
  readonly complete: boolean;
  readonly loading?: boolean;
  readonly error?: unknown;
  readonly retry?: () => void;
  /** Reads the next page; left out when there is none. */
  readonly more?: () => void;
}

/** What `DataTable.svelte` is given. */
export interface TableProps<T> {
  /** What the table lists, for a screen reader. */
  label: string;
  list: TableList<T>;
  key: (row: T) => string;
  columns: readonly TableColumn<T>[];
  /** The page's own empty state: one line and one button. */
  empty: Snippet;
  /** The search and the filters above the table. */
  filters?: Snippet;
  /** Given only while a search or a filter is on: a list without rows is then "No match", with this as its button. */
  clearFilters?: () => void;
  /** The row's menu or buttons. Left out for a person who may only read. */
  acts?: Snippet<[T]>;
  /** The order the rows come in; it is not written into the address. */
  first?: Sort;
  /** The name the person's choice of columns is kept under. Without it there is no "Columns" menu. */
  id?: string;
  /** The name of the sort in the address, for a page with two tables. */
  param?: string;
}

export interface Sort {
  readonly id: string;
  readonly desc: boolean;
}

/** How the rows arrived. */
export interface Loaded {
  /** Every row of the list is here, so the browser may sort them. */
  readonly complete: boolean;
  /** The server sorts: a press reads the list again. */
  readonly server: boolean;
}

/**
 * Whether the header sorts. A list read a page at a time is not sorted in the browser: the first rows of the pages read
 * so far would look like the first rows of the list.
 */
export function sortable<T>(column: Column<T>, { complete, server }: Loaded): boolean {
  return server ? column.serverSort === true : complete && column.value !== undefined;
}

/** `?sort=name` or `?sort=-updated`; an unknown or unsortable column is as if none were given. */
export function parseSort<T>(
  params: Pick<URLSearchParams, "get">,
  columns: readonly Column<T>[],
  loaded: Loaded,
  key = "sort",
): Sort | undefined {
  const raw = params.get(key) ?? "";
  const desc = raw.startsWith("-");
  const id = desc ? raw.slice(1) : raw;
  const column = columns.find((c) => c.id === id);
  return column && sortable(column, loaded) ? { id, desc } : undefined;
}

/** The address's query with `sort` in it and everything else kept; the table's own order (`first`) is left out. */
export function sortSearch(
  params: Pick<URLSearchParams, "toString">,
  sort: Sort | undefined,
  first?: Sort,
  key = "sort",
): string {
  const next = new URLSearchParams(params.toString());
  if (!sort || (sort.id === first?.id && sort.desc === first.desc)) next.delete(key);
  else next.set(key, (sort.desc ? "-" : "") + sort.id);
  const text = next.toString();
  return text ? `?${text}` : "";
}

/** A press on a header: another column starts in its own first direction, the same one turns around. */
export function pressed<T>(column: Column<T>, now: Sort | undefined): Sort {
  if (now?.id === column.id) return { id: column.id, desc: !now.desc };
  return { id: column.id, desc: column.highFirst === true };
}

/** For the header cell: `undefined` on a column that does not sort, so that it is not announced as sortable. */
export function ariaSort(
  id: string,
  sort: Sort | undefined,
  can: boolean,
): "ascending" | "descending" | "none" | undefined {
  if (!can) return undefined;
  if (sort?.id !== id) return "none";
  return sort.desc ? "descending" : "ascending";
}

const missing = (v: SortValue): v is null | undefined | "" =>
  v === undefined || v === null || v === "" || Number.isNaN(v);

/** A new list in order. Equal rows keep the order they came in, in both directions. */
export function sortRows<T>(rows: readonly T[], column: Column<T> | undefined, desc: boolean, locale: string): T[] {
  const value = column?.value;
  if (!value) return [...rows];
  const words = new Intl.Collator(locale, { numeric: true, sensitivity: "base" });
  return rows
    .map((row) => ({ row, v: value(row) }))
    .sort((a, b) => {
      if (missing(a.v) || missing(b.v)) return Number(missing(a.v)) - Number(missing(b.v));
      const order =
        typeof a.v === "number" && typeof b.v === "number" ? a.v - b.v : words.compare(String(a.v), String(b.v));
      return desc ? -order : order;
    })
    .map(({ row }) => row);
}

/** The person's choice, as differences from the table's own columns, so that a column added later still shows. */
export interface Chosen {
  readonly shown: readonly string[];
  readonly hidden: readonly string[];
}

export const NOT_CHOSEN: Chosen = { shown: [], hidden: [] };

/** The stored choice; anything that is not one is no choice. */
export function parseChosen(stored: string | null): Chosen {
  try {
    const v: unknown = JSON.parse(stored ?? "null");
    if (typeof v !== "object" || v === null) return NOT_CHOSEN;
    const ids = (x: unknown) => (Array.isArray(x) ? x.filter((i): i is string => typeof i === "string") : []);
    return { shown: ids("shown" in v ? v.shown : []), hidden: ids("hidden" in v ? v.hidden : []) };
  } catch {
    return NOT_CHOSEN;
  }
}

/** What to store: nothing when the person is back at the table's own columns. */
export function storedChoice(chosen: Chosen): string | null {
  return chosen.shown.length + chosen.hidden.length > 0 ? JSON.stringify(chosen) : null;
}

export function isShown<T>(column: Column<T>, chosen: Chosen): boolean {
  if (column.show === "always") return true;
  return column.show === "optional" ? chosen.shown.includes(column.id) : !chosen.hidden.includes(column.id);
}

export function choose<T>(column: Column<T>, on: boolean, chosen: Chosen): Chosen {
  const without = (ids: readonly string[]) => ids.filter((i) => i !== column.id);
  const shown = without(chosen.shown);
  const hidden = without(chosen.hidden);
  if (column.show === "always") return { shown, hidden };
  if (column.show === "optional") return { shown: on ? [...shown, column.id] : shown, hidden };
  return { shown, hidden: on ? hidden : [...hidden, column.id] };
}
