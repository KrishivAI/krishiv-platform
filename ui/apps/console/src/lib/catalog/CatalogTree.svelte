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
  import { resolve } from "$app/paths";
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
  import { kindWord } from "./kinds.ts";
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
    files = false,
  }: {
    ws: string;
    onInsert?: (text: string) => void;
    /** Explorer only: the names of the page being shown, from the catalog down; none on the catalog list. */
    at?: readonly string[];
    /** The kind of the object being shown, for a table and a function of one name. Not known: not a function. */
    kind?: string;
    /** Explorer only: a volume leads to its files. */
    files?: boolean;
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
    linked
      ? {
          path,
          href:
            files && o.kind === "volume"
              ? resolve("/(app)/w/[ws]/files/[...volume]", { ws, volume: path.map(encodeURIComponent).join("/") })
              : addressOf(ws, ...path) + (o.kind === "function" ? "?kind=function" : ""),
          callable: o.kind === "function",
        }
      : {};
  const database = (...path: string[]) => (linked ? { path, href: addressOf(ws, "__database", ...path) } : {});
  let root = $state<HTMLUListElement>();

  // The SQL page opens the way to the first tables by itself, once: the person's own data, not the samples.
  let opened: string | undefined;
  function openFirst(catalogs: CatalogSummary[]): void {
    const first = catalogs.find((c) => c.kind !== "foreign" && c.name !== "samples");
    if (linked || opened !== undefined || !first) return;
    opened = first.id;
    tree.expanded.add(`k:${first.id}`);
  }
  function openOnly(catalog: string, schemas: SchemaSummary[], more: boolean): void {
    if (opened !== catalog) return;
    opened = "";
    const [only] = schemas;
    if (only && schemas.length === 1 && !more) tree.expanded.add(`s:${only.id}`);
  }

  /** Objects with columns open to them; other kinds are leaves. */
  const WITH_COLUMNS = new Set(["table", "view"]);
  const objectIcon = (kind: string): IconName =>
    WITH_COLUMNS.has(kind) ? "table" : kind === "volume" ? "folder" : "file";

  function visible(): HTMLElement[] {
    return root ? [...root.querySelectorAll<HTMLElement>('[role="treeitem"]')] : [];
  }

  const rowOf = (key: string | undefined): HTMLElement | undefined =>
    key === undefined ? undefined : (root?.querySelector<HTMLElement>(`[data-key="${CSS.escape(key)}"]`) ?? undefined);

  /** The line whose button was pressed last, and the row above it: what it asked for may take the line away. */
  let pressed: { li: HTMLElement; key: string; before: string | undefined } | undefined;

  // The line itself takes the focus: its button is disabled while the next page is read.
  function onclick(e: MouseEvent): void {
    const li = (e.target as Element).closest("button")?.closest<HTMLElement>(".k-tree-note");
    if (!li) return;
    const items = visible();
    // While the tree has no row the line has no key, and the first row to come takes its place.
    const key = li.dataset.key ?? "";
    pressed = { li, key, before: items[items.indexOf(li) - 1]?.dataset.key };
    tree.active = key;
    li.focus();
  }

  // Until a row is chosen, or when the chosen row closes away, the first row takes Tab focus. `tree.rows` re-runs
  // this when a level's rows arrive or go, and `tree.notes` when a line with a button does.
  $effect(() => {
    void tree.rows;
    void tree.notes;
    // A pressed line that is gone hands its place to the line that replaced it, else to the row above it.
    const held = pressed && !pressed.li.isConnected && tree.active === pressed.key ? pressed : undefined;
    const same = rowOf(held?.key);
    const next = held && (same ?? rowOf(held.before) ?? visible()[0]);
    if (held && next) {
      pressed = same ? { ...held, li: same } : undefined;
      tree.active = next.dataset.key;
      if (document.activeElement === document.body) next.focus();
    }
    if (!rowOf(tree.active)) {
      const first = visible()[0]?.dataset.key;
      if (first !== undefined && first !== tree.active) tree.active = first;
    }
  });

  async function onkeydown(e: KeyboardEvent): Promise<void> {
    // A button inside a row ("Insert", "Show more", "Try again") keeps its own Enter and Space.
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
    else if (action.kind === "insert" && li.matches(".k-tree-note")) li.querySelector("button")?.click();
    else if (action.kind === "insert") {
      if (li.dataset.href === undefined) onInsert?.(li.dataset.insert ?? "");
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- addressOf writes a resolved address
      else await goto(li.dataset.href, { reset: false });
    }
    tree.active = tree.chosen = key;
    await tick();
    rowOf(key)?.focus();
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
      kind={kindWord(o.kind)}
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
      kind={kindWord(o.kind)}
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
    <TreeLevel level={3} parent={`s:${sch.id}`} query={() => objectsQuery(ws, sch.id)}>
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
    <TreeLevel level={3} parent={`fs:${cat.id}:${sch.name}`} query={() => foreignTablesQuery(ws, cat.id, sch.name)}>
      {#snippet item(t: { id: string; name: string; kind: string })}
        <TreeRow
          key={`ft:${cat.id}:${sch.name}:${t.name}`}
          level={3}
          name={t.name}
          icon="table"
          insert={qualified(cat.name, sch.name, t.name)}
          kind={kindWord(t.kind)}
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
  {onclick}
  {onkeydown}
>
  <TreeLevel level={1} query={() => catalogsQuery(ws)} empty={m.treeNoCatalogs()} onfirst={openFirst}>
    {#snippet item(cat: CatalogSummary)}
      <TreeRow
        key={`k:${cat.id}`}
        level={1}
        name={cat.name}
        icon="db"
        insert={qualified(cat.name)}
        kind={linked && cat.kind === "foreign" ? x.externalTag() : undefined}
        {...cat.kind === "foreign" ? database(cat.name) : page(cat.name)}
        {onInsert}
      >
        {#if cat.kind === "foreign"}
          <TreeLevel level={2} parent={`k:${cat.id}`} query={() => foreignSchemasQuery(ws, cat.id)}>
            {#snippet item(sch: { id: string; name: string })}{@render foreignSchemaRow(cat, sch)}{/snippet}
          </TreeLevel>
        {:else}
          <TreeLevel
            level={2}
            parent={`k:${cat.id}`}
            query={() => schemasQuery(ws, cat.id)}
            onfirst={(items: SchemaSummary[], more) => openOnly(cat.id, items, more)}
          >
            {#snippet item(sch: SchemaSummary)}{@render schemaRow(cat, sch)}{/snippet}
          </TreeLevel>
        {/if}
      </TreeRow>
    {/snippet}
  </TreeLevel>
</ul>
