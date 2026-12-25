<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog tree: catalogs > schemas > objects > a table's columns, each level read
     the first time its parent opens and paged with "Show more". Enter or a double click hands the row's quoted name
     to `onInsert` (the SQL editor inserts it at the cursor). In the explorer (`at` given) each row is a link to its
     page instead, Enter opens it, and a table's columns are left to its page.
     Keyboard: the WAI-ARIA tree view (treenav.ts) with a roving tabindex over the visible rows. -->
<script lang="ts">
  import { tick } from "svelte";
  import { goto } from "$app/navigation";
  import * as x from "#lib/i18n/gen/external.ts";
  import * as m from "#lib/i18n/gen/sql.ts";
  import type { IconName } from "#lib/ui/icons.ts";
  import { foreignSchemasQuery, foreignTablesQuery } from "./external.ts";
  import { addressOf } from "./address.ts";
  import { qualified } from "./names.ts";
  import {
    catalogsQuery,
    objectsQuery,
    schemasQuery,
    type CatalogObject,
    type CatalogSummary,
    type SchemaSummary,
  } from "./queries.ts";
  import TreeColumns from "./TreeColumns.svelte";
  import TreeLevel from "./TreeLevel.svelte";
  import TreeRow from "./TreeRow.svelte";
  import { treeAction } from "./treenav.ts";
  import { setTree, TreeState } from "./treestate.svelte.ts";

  let {
    ws,
    onInsert,
    at,
    kind,
  }: {
    ws: string;
    onInsert?: (text: string) => void;
    /** Explorer only: the names of the page being shown, from the catalog down; none on the catalog list. */
    at?: readonly string[];
    /** The kind in the page's address, for a table and a function of one name. */
    kind?: string;
  } = $props();

  const tree = setTree(new TreeState());
  $effect.pre(() => {
    tree.at = at;
    tree.kind = kind;
  });
  const linked = $derived(at !== undefined);
  /** A row's names and page; nothing in the SQL editor. */
  const page = (...path: string[]) => (linked ? { path, href: addressOf(ws, ...path) } : {});
  const objectPage = (o: CatalogObject, ...path: string[]) =>
    linked ? { path, href: addressOf(ws, ...path) + (o.kind === "function" ? "?kind=function" : "") } : {};
  const database = (...path: string[]) => (linked ? { path, href: addressOf(ws, "__database", ...path) } : {});
  let root = $state<HTMLUListElement>();

  /** Objects with columns open to them; other kinds are leaves. */
  const WITH_COLUMNS = new Set(["table", "view"]);
  const objectIcon = (kind: string): IconName => (WITH_COLUMNS.has(kind) ? "table" : "file");

  function visible(): HTMLElement[] {
    return root ? [...root.querySelectorAll<HTMLElement>('[role="treeitem"]')] : [];
  }

  // Until a row is chosen, or when the chosen row closes away, the first row takes Tab focus. `tree.rows` re-runs
  // this when a level's rows arrive or go.
  $effect(() => {
    void tree.rows;
    if (tree.active === undefined || !root?.querySelector(`[data-key="${CSS.escape(tree.active)}"]`)) {
      const first = visible()[0]?.dataset.key;
      if (first !== undefined && first !== tree.active) tree.active = first;
    }
  });

  async function onkeydown(e: KeyboardEvent): Promise<void> {
    // A button inside a row ("Show more", "Retry") keeps its own Enter and Space.
    if ((e.key === "Enter" || e.key === " ") && (e.target as Element).closest("button")) return;
    const items = visible();
    const at = items.findIndex((li) => li === (e.target as Element).closest('[role="treeitem"]'));
    const rows = items.map((li) => {
      const exp = li.getAttribute("aria-expanded");
      return { level: Number(li.getAttribute("aria-level")), expanded: exp === null ? null : exp === "true" };
    });
    const action = treeAction(rows, at, e.key);
    const li = action ? items[action.index] : undefined;
    const key = li?.dataset.key;
    if (!action || !li || key === undefined) return;
    e.preventDefault();
    if (action.kind === "expand") tree.expanded.add(key);
    else if (action.kind === "collapse") tree.expanded.delete(key);
    else if (action.kind === "insert") {
      if (li.dataset.href === undefined) onInsert?.(li.dataset.insert ?? "");
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf writes a resolved address
      else await goto(li.dataset.href, { reset: false });
    }
    tree.active = key;
    await tick();
    root?.querySelector<HTMLElement>(`[data-key="${CSS.escape(key)}"]`)?.focus();
  }
</script>

{#snippet objectRow(cat: CatalogSummary, sch: SchemaSummary, o: CatalogObject)}
  {#if !linked && WITH_COLUMNS.has(o.kind)}
    <TreeRow
      key={`o:${o.id}`}
      level={3}
      name={o.name}
      icon={objectIcon(o.kind)}
      insert={qualified(cat.name, sch.name, o.name)}
      type={o.kind}
      {onInsert}
    >
      <TreeColumns {ws} id={o.id} {onInsert} />
    </TreeRow>
  {:else}
    <TreeRow
      key={`o:${o.id}`}
      level={3}
      name={o.name}
      icon={objectIcon(o.kind)}
      insert={qualified(cat.name, sch.name, o.name)}
      type={o.kind}
      {...objectPage(o, cat.name, sch.name, o.name)}
      {onInsert}
    />
  {/if}
{/snippet}

{#snippet schemaRow(cat: CatalogSummary, sch: SchemaSummary)}
  <TreeRow
    key={`s:${sch.id}`}
    level={2}
    name={sch.name}
    icon="layers"
    insert={qualified(cat.name, sch.name)}
    {...page(cat.name, sch.name)}
    {onInsert}
  >
    <TreeLevel query={() => objectsQuery(ws, sch.id)}>
      {#snippet item(o: CatalogObject)}{@render objectRow(cat, sch, o)}{/snippet}
    </TreeLevel>
  </TreeRow>
{/snippet}

<!-- A registered database has no ids below its catalog, so its rows are keyed by the names under the catalog's id. -->
{#snippet foreignSchemaRow(cat: CatalogSummary, sch: { id: string; name: string })}
  <TreeRow
    key={`fs:${cat.id}:${sch.name}`}
    level={2}
    name={sch.name}
    icon="layers"
    insert={qualified(cat.name, sch.name)}
    {...database(cat.name, sch.name)}
    {onInsert}
  >
    <TreeLevel query={() => foreignTablesQuery(ws, cat.id, sch.name)}>
      {#snippet item(t: { id: string; name: string; kind: string })}
        <TreeRow
          key={`ft:${cat.id}:${sch.name}:${t.name}`}
          level={3}
          name={t.name}
          icon="table"
          insert={qualified(cat.name, sch.name, t.name)}
          type={t.kind}
          {...database(cat.name, sch.name, t.name)}
          {onInsert}
        />
      {/snippet}
    </TreeLevel>
  </TreeRow>
{/snippet}

<!-- A tree takes its keys on the container (WAI-ARIA). A tree must own rows, so while it holds only a line of text
     (reading, empty, failed) it is a named group. -->
<ul
  class="k-tree"
  role={tree.rows > 0 ? "tree" : "group"}
  aria-label={m.catalogTreeLabel()}
  bind:this={root}
  {onkeydown}
>
  <TreeLevel query={() => catalogsQuery(ws)}>
    {#snippet item(cat: CatalogSummary)}
      <TreeRow
        key={`k:${cat.id}`}
        level={1}
        name={cat.name}
        icon="db"
        insert={qualified(cat.name)}
        type={linked && cat.kind === "foreign" ? x.externalTag() : undefined}
        {...cat.kind === "foreign" ? database(cat.name) : page(cat.name)}
        {onInsert}
      >
        {#if cat.kind === "foreign"}
          <TreeLevel query={() => foreignSchemasQuery(ws, cat.id)}>
            {#snippet item(sch: { id: string; name: string })}{@render foreignSchemaRow(cat, sch)}{/snippet}
          </TreeLevel>
        {:else}
          <TreeLevel query={() => schemasQuery(ws, cat.id)}>
            {#snippet item(sch: SchemaSummary)}{@render schemaRow(cat, sch)}{/snippet}
          </TreeLevel>
        {/if}
      </TreeRow>
    {/snippet}
  </TreeLevel>
</ul>
