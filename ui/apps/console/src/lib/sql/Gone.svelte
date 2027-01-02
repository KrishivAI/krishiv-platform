<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  What can no longer be shown: a query that is not there, a result that expired, or rows the compute dropped
  or that could not be read, all of them ("rows") or those after the shown ones ("next", "unread"),
  and a statement that was cancelled before it finished.
  Loaded once one of them is.
-->
<script lang="ts">
  import type { Snippet } from "svelte";
  import * as m from "#lib/i18n/gen/sql_gone.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { monthText } from "#lib/month.ts";
  import Empty from "#lib/states/Empty.svelte";

  let {
    what,
    actions,
    stoppedByBudget,
    computeStopped = false,
  }: {
    what: "query" | "expired" | "rows" | "next" | "unread" | "cancelled";
    actions?: Snippet;
    /** The budget that cancelled the statement, if one did. */
    stoppedByBudget?: { name: string; month: string } | null;
    /** The compute that ran the statement is stopped now: that is why its rows are gone. */
    computeStopped?: boolean;
  } = $props();
</script>

{#if what === "cancelled"}
  <p class="sqlx-ok" role="status">
    <span class="k-badge">{m.stateCancelled()}</span>
    <span>
      {stoppedByBudget
        ? m.stoppedByBudget({ name: stoppedByBudget.name, month: monthText(stoppedByBudget.month, locale()) })
        : m.cancelledBody()}
    </span>
  </p>
  {#if actions}<div class="sqlx-strip">{@render actions()}</div>{/if}
{:else if what === "next" || what === "unread"}
  <p class="sqlx-note" role="alert">
    {what === "next" ? m.pageGone() : m.pageFailed()}
    {@render actions?.()}
  </p>
{:else if what === "query"}
  <Empty icon="code" title={m.queryMissingTitle()} body={m.queryMissingBody()} {actions} />
{:else if computeStopped}
  <Empty icon="hist" title={m.goneTitle()} body={m.stoppedBody()} {actions} />
{:else if what === "expired"}
  <Empty icon="hist" title={m.expiredTitle()} body={m.expiredBody()} {actions} />
{:else}
  <Empty icon="hist" title={m.goneTitle()} body={m.goneBody()} {actions} />
{/if}
