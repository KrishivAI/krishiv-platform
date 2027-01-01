<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!--
  @component
  Why the open file is not saved: a save that holds back a move elsewhere, or a change made to the file by someone else, or a query that only its project changes.
  Loaded once there is such a problem.
-->
<script lang="ts">
  import * as m from "#lib/i18n/gen/save_problem.ts";

  let {
    name,
    stuck,
    conflict,
    managed,
    onleave,
    ontheirs,
    oncopy,
  }: {
    name: string;
    stuck?: { saving: boolean };
    conflict: boolean;
    /** The query changes only with its project. */
    managed: boolean;
    onleave: () => void;
    ontheirs: () => void;
    oncopy: () => void;
  } = $props();
</script>

{#if stuck}
  <div class="sqlx-conflict" role="alert" aria-labelledby="sqlx-stuck-t">
    <p id="sqlx-stuck-t" class="sqlx-ask-t">{stuck.saving ? m.heldSlowTitle() : m.heldTitle()}</p>
    <p>{stuck.saving ? m.heldSlowBody({ name }) : m.heldBody({ name })}</p>
    <div class="sqlx-ask-a">
      <button class="k-btn" onclick={onleave}>{m.leaveUnsaved()}</button>
    </div>
  </div>
{/if}
{#if conflict}
  <div class="sqlx-conflict" role="alert" aria-labelledby="sqlx-conflict-t">
    <p id="sqlx-conflict-t" class="sqlx-ask-t">{managed ? m.managedTitle() : m.changedTitle()}</p>
    <p>{managed ? m.managedBody() : m.changedBody({ name })}</p>
    <div class="sqlx-ask-a">
      <button class="k-btn" onclick={ontheirs}>{managed ? m.dropMine() : m.openTheirs()}</button>
      <button class="k-btn k-btn--primary" onclick={oncopy}>{m.saveCopy()}</button>
    </div>
  </div>
{/if}
