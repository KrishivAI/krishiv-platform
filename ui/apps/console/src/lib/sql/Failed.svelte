<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  Why a run failed: what happened, on which line, and one button that helps. The class, the SQLSTATE and the support id
  are for whoever is asked for help, so they wait behind "Details for support". Loaded once a run has failed.
-->
<script lang="ts">
  import * as m from "#lib/i18n/gen/sql_failed.ts";
  import * as sql from "#lib/i18n/gen/sql.ts";
  import { errorHint } from "#lib/sql/hint.ts";
  import { failureBody, type Statement } from "#lib/sql/model.ts";
  import { quickFix } from "#lib/sql/quick-fix.ts";
  import SupportId from "#lib/states/SupportId.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    s,
    text,
    at,
    inEditor,
    canEdit,
    ongo,
    onfix,
  }: {
    s: Pick<Statement, "error">;
    /** The text that ran: the engine's place is in it. */
    text: string;
    at: { line: number; column?: number | undefined } | null;
    /** Whether the editor still holds that text: only then can a button go to the line or correct it. */
    inEditor: boolean;
    /** Whether the editor may be written in: a query that is only read is not corrected. */
    canEdit: boolean;
    ongo: (line: number, column: number | undefined) => void;
    onfix: (fix: { from: number; to: number; insert: string }) => void;
  } = $props();

  const TRY_DIVIDE = "try_divide";
  const TITLES: Record<string, () => string> = {
    DIVIDE_BY_ZERO: m.divisionTitle,
    UNRESOLVED_COLUMN: m.columnTitle,
    TABLE_OR_VIEW_NOT_FOUND: m.objectTitle,
    PARSE_SYNTAX_ERROR: m.syntaxTitle,
  };

  const why = $derived(s.error && failureBody(s.error));
  const title = $derived((TITLES[why?.class?.split(".", 1)[0] ?? ""] ?? m.failedTitle)());
  const fix = $derived(inEditor && canEdit ? quickFix(s, text) : null);
  const cls = $derived(
    !why?.class
      ? undefined
      : why.sqlstate
        ? sql.errorClassSqlstate({ class: why.class, sqlstate: why.sqlstate })
        : sql.errorClass({ class: why.class }),
  );
  const hint = $derived(why?.hint || errorHint(why?.class));
</script>

<div class="k-error sqlx-failed" role="alert">
  <Icon name="err" />
  <h3>{title}</h3>
  <p>
    {at ? `${m.failedLine({ line: at.line })} ` : ""}{fix ? m.tryDivideBody({ name: TRY_DIVIDE }) : why?.message}
  </p>
  {#if hint && !fix}<p class="muted">{hint}</p>{/if}
  {#if fix}
    <div class="acts">
      <button class="k-btn" onclick={() => onfix(fix)}>{m.useTryDivide({ name: TRY_DIVIDE })}</button>
    </div>
  {:else if at && inEditor}
    <div class="acts">
      <button class="k-btn" onclick={() => ongo(at.line, at.column)}>{m.goToLine({ line: at.line })}</button>
    </div>
  {/if}
  {#if cls || why?.support_id || at?.column}
    <details class="sqlx-support">
      <summary>{m.support()}</summary>
      {#if fix}<p>{why?.message}</p>{/if}
      {#if at?.column}<p>{m.failedAt({ line: at.line, column: at.column })}</p>{/if}
      {#if cls}<p class="cls">{cls}</p>{/if}
      {#if why?.support_id}<SupportId id={why.support_id} />{/if}
    </details>
  {/if}
</div>
