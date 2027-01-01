<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- How to restore: the commands to run on the host, with the chosen backup's id in them, the newest complete one's until
     another is chosen. Loaded when the Restore tab is opened. -->
<script lang="ts">
  import * as r from "#lib/i18n/gen/backup-restore.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import Command from "#lib/ui/Command.svelte";
  import Field from "#lib/ui/Field.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { RELEASE_COMMAND, restoreCommands, UNDO_COMMAND, whenText, type Backup } from "./backups.ts";

  /** `more`: the list has older ones that were not read. */
  let { backups, more }: { backups: readonly Backup[]; more: boolean } = $props();

  const id = $props.id();
  const complete = $derived(backups.filter((b) => b.state === "complete"));
  let chosen = $state<string>();
  const which = $derived(chosen ?? complete[0]?.id);
  const commands = $derived(restoreCommands(which));
</script>

<section class="k-part k-measure" aria-labelledby="{id}-r">
  <div class="k-part-head">
    <div class="row">
      <h2 id="{id}-r">{r.restore()}</h2>
      <HelpTip topic={r.restore()} help={r.restoreHelp()} />
    </div>
  </div>
  <div class="stack">
    <p>{r.restoreLoses()}</p>
    <p>{r.restoreKit()}</p>
    {#if complete.length}
      <Field label={r.restoreWhich()} hint={more ? r.restoreWhichHelp() : undefined}>
        {#snippet control(at)}
          <span class="k-select-wrap">
            <select class="k-select" {...at} bind:value={() => which, (to) => (chosen = to)}>
              {#each complete as b (b.id)}<option value={b.id}>
                  {whenText(b.requested_at, locale(), timeZone())}
                </option>{/each}
            </select>
            <Icon name="cd" small />
          </span>
        {/snippet}
      </Field>
    {:else}
      <p class="muted">{r.restoreNone()}</p>
    {/if}
    <p>{r.restoreTry()}</p>
    <Command command={commands.attempt} label={r.copyTry()} />
    <p>{r.restoreRun()}</p>
    <Command command={commands.run} label={r.copyRun()} />
    <p>{r.restoreHeld()}</p>
    <Command command={RELEASE_COMMAND} label={r.copyRelease()} />
    <p>{r.restoreUndo()}</p>
    <Command command={UNDO_COMMAND} label={r.copyUndo()} />
  </div>
</section>
