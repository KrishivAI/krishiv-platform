<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  Why a run failed, with the place in the statement the engine names. Loaded once a run has failed.
-->
<script lang="ts">
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/sql_failed.ts";
  import SqlError from "#lib/sql/SqlError.svelte";

  let {
    why,
    at,
    inEditor,
    ongo,
  }: {
    why: ConstructorParameters<typeof ApiError>[1];
    at: { line: number; column?: number | undefined } | null;
    inEditor: boolean;
    ongo: (line: number, column: number | undefined) => void;
  } = $props();
</script>

<div class="sqlx-failed">
  <SqlError error={new ApiError(422, why)} title={m.failedTitle()} />
  {#if at}
    {@const line = at.line}
    <p class="sqlx-at">
      <span>{at.column ? m.failedAt({ line, column: at.column }) : m.failedAtLine({ line })}</span>
      {#if inEditor}
        <button class="k-btn k-btn--sm" onclick={() => ongo(line, at.column)}>
          {m.goToLine({ line })}
        </button>
      {/if}
    </p>
  {/if}
</div>
