<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One panel: its title, its rows in its form, when they were read, its query, and its own error. A panel never
     fails its neighbours. While a newer run is on its way the last rows stay, dimmed. -->
<script lang="ts">
  import type { Snippet } from "svelte";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/dashboards-panel.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import MoreMenu from "#lib/ui/MoreMenu.svelte";
  import { hasRows, type Panel, type PanelRun } from "./document.ts";
  import { placed } from "./placed.ts";
  import { panelRowsQuery, panelStatementQuery } from "./queries.ts";
  import { chartData, isTime, MAX_BARS, MOST, numberData } from "./rows.ts";
  import { clockText, notAllowed } from "./text.ts";

  let {
    ws,
    panel,
    run,
    renewing,
    now,
    retry,
    tools,
    corner,
    chosen = false,
    flow = false,
    still = false,
    fixed = false,
    hint,
    href,
  }: {
    ws: string;
    panel: Panel;
    /** This panel's part of the last run; undefined until the first run answers. */
    run: PanelRun | undefined;
    /** A newer run is on its way. */
    renewing: boolean;
    now: number;
    retry: () => void;
    /** While editing: what stands at the end of the head in place of the table switch. */
    tools?: Snippet;
    /** While editing: the corner that resizes the panel. */
    corner?: Snippet;
    /** While editing: this panel's settings are open. */
    chosen?: boolean;
    /** In a grid of widths (`.db-flow`): what one does with the panel is in a menu, and nothing stands under it. */
    flow?: boolean;
    /** Its rows are only looked at: the dashboard is being arranged. */
    still?: boolean;
    /** Its query does not read the dashboard's period. */
    fixed?: boolean;
    /** Said in place of the rows while there is no run to wait for. */
    hint?: string | undefined;
    /** On another page than its dashboard: where the title leads. What one does with the panel is done there. */
    href?: string | undefined;
  } = $props();

  const id = $derived(run?.statement_id ?? undefined);
  const statement = createQuery(() => panelStatementQuery(ws, hasRows(panel) ? id : undefined));
  const done = $derived(statement.data?.state === "succeeded");
  const rows = createQuery(() => panelRowsQuery(ws, id, MOST[panel.viz.type], done && MOST[panel.viz.type] > 0));
  const title = $derived(panel.title || m.untitled());
  const chart = $derived(panel.viz.type === "line" || panel.viz.type === "bar");
  let table = $state(false);

  type Failure = { class: string; message: string };
  const failure = $derived.by((): Failure | null => {
    if (run?.error_class) return { class: run.error_class, message: run.error_message ?? "" };
    const s = statement.data;
    if (s?.state === "failed") return s.error ?? { class: "", message: "" };
    return s?.state === "cancelled" ? { class: "", message: m.cancelledBody() } : null;
  });
  const gone = $derived(
    rows.error instanceof ApiError && (rows.error.status === 404 || rows.error.status === 410) ? rows.error : null,
  );
  const dim = $derived(renewing || rows.isPlaceholderData);
  const at = $derived(statement.data?.finished_at ?? statement.data?.submitted_at);
  const headId = $derived(`panel-${panel.id}`);
</script>

{#snippet note(head: string, body: string, cls?: string)}
  <div class="db-fail">
    <Icon name="warn" small />
    <div>
      <strong>{head}</strong>
      {#if body}<p>{body}</p>{:else if cls}<code>{cls}</code>{/if}
      {#if flow && id}
        <p>
          <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id })} aria-label={m.openQueryOf({ title })}>
            {m.openQuery()}
          </a>
        </p>
      {/if}
    </div>
  </div>
{/snippet}

{#snippet plain(text: string)}<p class="db-empty">{text}</p>{/snippet}

<section
  class={["db-panel", `db-panel--${panel.viz.type}`, chosen && "db-panel--chosen"]}
  aria-labelledby={headId}
  {@attach placed(panel.grid)}
>
  <header class="db-panel-head">
    <!-- eslint-disable svelte/no-navigation-without-resolve -- the caller resolves the address -->
    <h2 id={headId}>
      {#if href}<a {href}>{title}</a>{:else}{title}{/if}
    </h2>
    <!-- eslint-enable svelte/no-navigation-without-resolve -->
    {#if tools}
      {@render tools()}
    {:else if flow}
      {#if id && hasRows(panel) && !href}
        <MoreMenu name={title}>
          {#snippet items(close)}
            {#if chart && rows.data && !failure}
              <button
                role="menuitem"
                onclick={() => {
                  table = !table;
                  close();
                }}
              >
                <Icon name={table ? "usage" : "table"} small />{table ? m.showChart() : m.showTable()}
              </button>
            {/if}
            <a role="menuitem" href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id })} onclick={close}>
              <Icon name="code" small />{m.openQuery()}
            </a>
          {/snippet}
        </MoreMenu>
      {/if}
    {:else if chart && rows.data && !failure}
      <button
        class="k-btn k-btn--ghost k-btn--sm k-btn--icon"
        aria-pressed={table}
        aria-label={`${table ? m.showChart() : m.showTable()}: ${title}`}
        title={table ? m.showChart() : m.showTable()}
        onclick={() => (table = !table)}
      >
        <Icon name={table ? "usage" : "table"} small />
      </button>
    {/if}
  </header>
  <div
    class={["db-body", dim && "db-body--old"]}
    inert={still}
    aria-busy={hasRows(panel) && !rows.data && !failure && !hint}
  >
    {#if panel.viz.type === "text"}
      {@const text = panel.viz.markdown}
      <Lazy load={() => import("./TextTile.svelte")} loading={Loading}>
        {#snippet children(TextTile)}<TextTile {text} />{/snippet}
      </Lazy>
    {:else if panel.viz.type === "unknown" || panel.source.type === "unknown"}
      {@render note(m.unknownTitle(), m.unknownBody())}
    {:else if hint}
      {@render plain(hint)}
    {:else if failure}
      {#if notAllowed(failure.class)}
        {@render note(m.noAccessTitle(), m.noAccessBody())}
      {:else if failure.class === "KRISHIV_SAVED_QUERY_REFERENCE_NOT_FOUND"}
        {@render note(m.noQueryTitle(), m.noQueryBody())}
      {:else}
        {@render note(m.failedTitle(), failure.message, failure.class)}
      {/if}
    {:else if gone}
      {@render note(m.failedTitle(), m.expiredBody())}
    {:else if statement.isError || rows.isError}
      <ErrorState error={statement.error ?? rows.error} onRetry={retry} />
    {:else if !rows.data}
      <span class="sr-only">{m.loadingPanel({ title })}</span>
      <Loading lines={panel.viz.type === "number" ? 1 : 4} />
    {:else if rows.data.rows.length === 0}
      {@render plain(m.noRows())}
    {:else if panel.viz.type === "number"}
      {@const n = numberData(rows.data, panel.viz.value)}
      {#if n === null}
        {@render note(m.failedTitle(), m.noColumn({ column: panel.viz.value }))}
      {:else if n === "empty"}
        {@render plain(m.noRows())}
      {:else}
        <Lazy load={() => import("./NumberTile.svelte")} loading={Loading}>
          {#snippet children(NumberTile)}<NumberTile data={n} />{/snippet}
        </Lazy>
      {/if}
    {:else if panel.viz.type === "table" || table}
      {@const read = rows.data}
      <Lazy load={() => import("./PanelTable.svelte")} loading={Loading}>
        {#snippet children(PanelTable)}<PanelTable rows={read} {title} />{/snippet}
      </Lazy>
    {:else}
      {@const d = chartData(
        rows.data,
        panel.viz.x,
        panel.viz.y,
        panel.viz.type === "line" || isTime(rows.data.columns, panel.viz.x),
      )}
      {#if "missing" in d}
        {@render note(m.failedTitle(), m.noColumn({ column: d.missing }))}
      {:else if panel.viz.type === "line"}
        <Lazy load={() => import("./LineChart.svelte")} loading={Loading}>
          {#snippet children(LineChart)}<LineChart data={d} {title} />{/snippet}
        </Lazy>
        {#if rows.data.more}
          <p class="db-note">{m.firstRows({ shown: new Intl.NumberFormat(locale()).format(rows.data.rows.length) })}</p>
        {/if}
      {:else if d.axis === "time"}
        <Lazy load={() => import("./ColumnChart.svelte")} loading={Loading}>
          {#snippet children(ColumnChart)}<ColumnChart data={d} {title} />{/snippet}
        </Lazy>
        {#if rows.data.more}
          <p class="db-note">{m.firstRows({ shown: new Intl.NumberFormat(locale()).format(rows.data.rows.length) })}</p>
        {/if}
      {:else}
        <Lazy load={() => import("./BarChart.svelte")} loading={Loading}>
          {#snippet children(BarChart)}<BarChart data={d} {title} lined={flow} />{/snippet}
        </Lazy>
        {#if rows.data.more || rows.data.rows.length > MAX_BARS}<p class="db-note">
            {m.firstRows({ shown: MAX_BARS })}
          </p>{/if}
      {/if}
      {#if !("missing" in d) && d.hidden > 0}<p class="db-note">{m.firstSeries({ hidden: d.hidden })}</p>{/if}
    {/if}
    {#if fixed && rows.data && !failure}<p class="db-note">{m.notByPeriod()}</p>{/if}
  </div>
  {#if id && hasRows(panel) && !flow}
    <footer class="db-foot">
      {#if at}<span>{m.asOf({ time: clockText(Date.parse(at), now, locale()) })}</span>{/if}
      <a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id })} aria-label={m.openQueryOf({ title })}>
        {m.openQuery()}
      </a>
    </footer>
  {/if}
  {@render corner?.()}
</section>
