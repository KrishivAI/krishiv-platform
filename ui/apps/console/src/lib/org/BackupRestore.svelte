<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How to restore: the commands to run on the host, with the newest complete backup's id in them. Loaded when the
     Restore tab is opened. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/backups.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import BackupCommand from "./BackupCommand.svelte";
  import { RELEASE_COMMAND, restoreCommands, UNDO_COMMAND, whenText, type Backup } from "./backups.ts";

  /** The part of the list's query this page reads. */
  interface List {
    isPending: boolean;
    data: unknown;
    error: unknown;
    refetch: () => unknown;
  }

  let { list, newest }: { list: List; newest: Backup | undefined } = $props();

  const id = $props.id();
  const commands = $derived(restoreCommands(newest?.id));
</script>

<section class="k-panel k-measure" aria-labelledby="{id}-r">
  <div class="k-panel-head">
    <h2 id="{id}-r">{m.restore()}</h2>
    <HelpTip topic={m.restore()} help={m.restoreHelp()} />
  </div>
  <div class="k-panel-body stack">
    <div class="k-callout k-callout--warn">
      <Icon name="warn" />
      <div class="bk-warn">
        <p>{m.restoreLoses()}</p>
        <p>{m.restoreKit()}</p>
      </div>
    </div>
    {#if list.isPending}
      <Loading lines={4} />
    {:else if !list.data}
      <ErrorState read error={list.error} onRetry={() => list.refetch()} />
    {:else}
      <p>{m.restoreTry()}</p>
      <BackupCommand command={commands.attempt} label={m.copyTry()} />
      <p>{m.restoreRun()}</p>
      <BackupCommand command={commands.run} label={m.copyRun()} />
      <p class="muted">
        {newest ? m.restoreNewest({ time: whenText(newest.requested_at, locale(), timeZone()) }) : m.restoreNone()}
      </p>
      <p>{m.restoreHeld()}</p>
      <BackupCommand command={RELEASE_COMMAND} label={m.copyRelease()} />
      <p>{m.restoreUndo()}</p>
      <BackupCommand command={UNDO_COMMAND} label={m.copyUndo()} />
    {/if}
  </div>
</section>
