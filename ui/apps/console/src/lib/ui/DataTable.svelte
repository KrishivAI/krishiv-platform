<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The one table for lists: sorting by a press on a header (kept in the address), chosen columns (kept in the
     browser), loading, empty, no match and error, and two-line rows on a phone. `ui/table.ts` decides, this draws.

       <DataTable label={m.title()} list={{ rows, complete: true }} key={(r) => r.id} {columns} {empty} {filters} {acts} />

     Every example is a page under `src/parts/table-*`. -->
<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import { goto } from "$app/navigation";
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import * as m from "#lib/i18n/gen/table.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { chosenColumns, rememberColumns } from "#lib/prefs.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "./Icon.svelte";
  import {
    ariaSort,
    choose,
    isShown,
    NOT_CHOSEN,
    parseChosen,
    parseSort,
    pressed,
    sortable,
    sortRows,
    sortSearch,
    storedChoice,
    type Chosen,
    type Sort,
    type TableColumn,
    type TableList,
  } from "./table.ts";

  let {
    label,
    list,
    key,
    columns,
    empty,
    filters,
    clearFilters,
    acts,
    first,
    id,
    param = "sort",
  }: {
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
  } = $props();

  // The server sorts as soon as one column says it can: the browser then leaves the order alone.
  const loaded = $derived({ complete: list.complete, server: columns.some((c) => c.serverSort) });
  const sort = $derived(parseSort(shownUrl().searchParams, columns, loaded, param) ?? first);
  const sortColumn = $derived(columns.find((c) => c.id === sort?.id));
  const rows = $derived(
    list.rows && sort && sortColumn && !loaded.server && sortable(sortColumn, loaded)
      ? sortRows(list.rows, sortColumn, sort.desc, locale())
      : list.rows,
  );
  const canSort = $derived(columns.filter((c) => sortable(c, loaded)));

  let chosen: Chosen = $derived(id ? parseChosen(chosenColumns(id)) : NOT_CHOSEN);
  const visible = $derived(columns.filter((c) => isShown(c, chosen)));
  const optional = $derived(id ? columns.filter((c) => c.show !== "always") : []);

  const none = $derived(rows?.length === 0 && !list.more && !list.error);

  let wrap: HTMLElement | undefined = $state();
  // The button that was pressed goes away with the last page, and with the cleared filter: the focus goes to the table.
  let waiting: "more" | "clear" | undefined = $state();
  $effect(() => {
    if (!waiting || !wrap || (waiting === "more" && list.more)) return;
    waiting = undefined;
    if (document.activeElement === document.body) wrap.focus();
  });

  function setSort(next: Sort) {
    const url = shownUrl();
    const search = sortSearch(url.searchParams, next, first, param);
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- the same page with its own query string
    void goto(`${url.pathname}${search}`, { replace: true, shallow: true });
  }

  function setChosen(next: Chosen) {
    chosen = next;
    if (id) rememberColumns(id, storedChoice(next));
  }

  function more() {
    if (list.loading) return;
    waiting = "more";
    list.more?.();
  }

  function clear() {
    waiting = "clear";
    clearFilters?.();
  }

  const classes = (c: TableColumn<T>) => [c.kind, c.wide && !chosen.shown.includes(c.id) && "wide"];
</script>

{#snippet cell(column: TableColumn<T>, row: T)}
  {@const text = column.text?.(row)}
  {@const to = column.kind === "lead" ? column.href?.(row) : undefined}
  <td
    class={[...classes(column), !column.cell && !text && "none"]}
    data-label={column.kind === "lead" || column.kind === "state" ? undefined : column.name}
  >
    {#if column.cell}
      {@render column.cell(row)}
    {:else if text && to}
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
      <a class="k-row-link" href={to}>{text}</a>
    {:else if text}
      {text}
    {:else}
      <span class="nul">{m.noValue()}</span>
    {/if}
  </td>
{/snippet}

{#if (filters && !(none && !clearFilters)) || (rows?.length && (optional.length || canSort.length))}
  <div class="k-table-bar">
    {#if filters}<div class="filters">{@render filters()}</div>{/if}
    {#if rows?.length && canSort.length}
      <!-- The headers are not drawn on a phone. -->
      <div class="phone">
        <Dropdown label={m.sortBy()} buttonClass="k-btn">
          {#snippet button()}{m.sortBy()}<Icon name="cd" small />{/snippet}
          {#snippet items(close)}
            {#each canSort as c (c.id)}
              {#each [false, true] as desc (desc)}
                <button
                  type="button"
                  role="menuitemradio"
                  aria-checked={sort?.id === c.id && sort.desc === desc}
                  onclick={() => {
                    close();
                    setSort({ id: c.id, desc });
                  }}
                >
                  {desc ? m.descending({ column: c.name }) : m.ascending({ column: c.name })}
                </button>
              {/each}
            {/each}
          {/snippet}
        </Dropdown>
      </div>
    {/if}
    {#if rows?.length && optional.length}
      <div class="desk">
        <Dropdown label={m.columns()} buttonClass="k-btn">
          {#snippet button()}{m.columns()}<Icon name="cd" small />{/snippet}
          {#snippet items(close)}
            {#each optional as c (c.id)}
              {@const on = isShown(c, chosen)}
              <button
                type="button"
                role="menuitemcheckbox"
                aria-checked={on}
                onclick={() => setChosen(choose(c, !on, chosen))}
              >
                {c.name}
              </button>
            {/each}
            {#if storedChoice(chosen)}
              <hr />
              <button
                type="button"
                role="menuitem"
                onclick={() => {
                  close();
                  setChosen(NOT_CHOSEN);
                }}
              >
                {m.defaultColumns()}
              </button>
            {/if}
          {/snippet}
        </Dropdown>
      </div>
    {/if}
  </div>
{/if}

{#if none && clearFilters}
  <Empty title={m.noMatch()} body={m.noMatchBody()} icon="search">
    {#snippet actions()}
      <button class="k-btn" type="button" onclick={clear}>{m.clearFilters()}</button>
    {/snippet}
  </Empty>
{:else if none}
  {@render empty()}
{:else if rows && (rows.length || (list.more && !list.error))}
  <!-- Without a row so far but with more to read, only the foot stands here. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="k-grid-wrap" bind:this={wrap} role="region" aria-label={label} tabindex="0">
    {#if rows.length}
      <table class="k-grid k-grid--rows" aria-label={label} aria-busy={list.loading ?? false}>
        <thead>
          <tr>
            {#each visible as c (c.id)}
              {@const can = sortable(c, loaded)}
              <th scope="col" class={classes(c)} aria-sort={ariaSort(c.id, sort, can)}>
                {#if can}
                  <button type="button" class="k-sort" onclick={() => setSort(pressed(c, sort))}>
                    {c.name}<span class={["dir", sort?.id === c.id && (sort.desc ? "desc" : "asc")]}>
                      <Icon name="cd" small />
                    </span>
                  </button>
                {:else}{c.name}{/if}
              </th>
            {/each}
            {#if acts}<th scope="col" class="acts"><span class="sr-only">{m.actions()}</span></th>{/if}
          </tr>
        </thead>
        <tbody>
          {#each rows as row (key(row))}
            <tr>
              {#each visible as c (c.id)}{@render cell(c, row)}{/each}
              {#if acts}<td class="acts">{@render acts(row)}</td>{/if}
            </tr>
          {/each}
        </tbody>
      </table>
    {/if}
    {#if list.more}
      <div class="k-grid-foot">
        <span role="status">{m.shown({ count: rows.length })}</span>
        {#if !list.error}
          <button class="k-btn k-btn--sm" type="button" aria-disabled={list.loading ?? false} onclick={more}>
            {m.showMore()}
          </button>
        {/if}
      </div>
    {/if}
  </div>
  {#if list.error}<ErrorState error={list.error} onRetry={list.retry} read />{/if}
{:else if list.error}
  <ErrorState error={list.error} onRetry={list.retry} read />
{:else}
  <div class="k-table-wait"><Loading stage={label} lines={5} /></div>
{/if}
