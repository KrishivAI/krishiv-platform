<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Share results", beside the result tabs, and the dialog it opens, which copies the rows for other people. Loaded apart
     from the SQL page; the dialog is loaded when it opens. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/sql.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import type { ResultColumn, Statement } from "./model.ts";

  let { ws, statement, columns }: { ws: string; statement: Statement; columns: ResultColumn[] } = $props();

  // A command has no rows to share.
  const shareable = $derived(
    statement.state === "succeeded" && statement.statement_kind !== "command" && columns.length > 0,
  );
  const shareDialog = () => import("#lib/share/ResultShareDialog.svelte");
  // The statement whose rows the dialog names: a new run does not change it under the reader's hands.
  let sharing = $state.raw<{ statement: Statement; columns: ResultColumn[] }>();
  let shareButton: HTMLButtonElement | undefined = $state();
  function shareClosed(): void {
    sharing = undefined;
    shareButton?.focus();
  }
</script>

{#if shareable}
  <button
    type="button"
    class="k-btn k-btn--sm sqlx-sharerows"
    aria-haspopup="dialog"
    bind:this={shareButton}
    onclick={() => (sharing = { statement, columns })}
  >
    {m.shareResults()}
  </button>
{/if}
{#if sharing}
  {@const it = sharing}
  <Lazy load={shareDialog}>
    {#snippet children(ResultShareDialog)}
      <ResultShareDialog {ws} statement={it.statement} columns={it.columns} onclose={shareClosed} />
    {/snippet}
  </Lazy>
{/if}
