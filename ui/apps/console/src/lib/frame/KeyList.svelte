<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The keys that work on every page of a workspace and of the person's own pages: `?`, or a command of the palette.
     The keys themselves are in `Frame.svelte`. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/keys.ts";

  let { creates, onclosed }: { /** "+ New" is here. */ creates: boolean; onclosed: () => void } = $props();

  let dialog: HTMLDialogElement | undefined = $state();
  const id = $props.id();
  $effect(() => dialog?.showModal());

  /** Each action with its keys; more than one key does the same. */
  const rows = $derived<[string, string[]][]>([
    [m.keysSearch(), ["/", "Ctrl K"]],
    ...(creates ? [[m.keysNew(), ["n"]] satisfies [string, string[]]] : []),
    [m.keysMove(), ["↑", "↓"]],
    [m.keysOpen(), ["Enter"]],
    [m.keysClose(), ["Esc"]],
    [m.keysShow(), ["?"]],
  ]);
</script>

<dialog bind:this={dialog} class="k-dialog k-confirm" aria-labelledby="{id}-h" onclose={onclosed}>
  <header><h2 id="{id}-h">{m.keysTitle()}</h2></header>
  <div class="body stack">
    <dl class="k-keys">
      {#each rows as [action, keys] (action)}
        <dt>{action}</dt>
        <dd>
          {#each keys as key, i (key)}{#if i}<span class="or">{m.keysOr()}</span>{/if}<kbd>{key}</kbd>{/each}
        </dd>
      {/each}
    </dl>
    <p class="k-keys-note">{m.keysTyping()}</p>
  </div>
  <footer>
    <button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.keysDone()}</button>
  </footer>
</dialog>
