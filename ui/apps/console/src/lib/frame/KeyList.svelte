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

  // The page takes both keys everywhere; the list names the one of the person's own keyboard.
  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  type Key = { sign: string; /** How it is read aloud, where the sign is not a word. */ name?: string };
  /** Each action with its keys; more than one key does the same. */
  const rows = $derived<[string, Key[]][]>([
    [m.keysSearch(), [{ sign: "/" }, mac ? { sign: "⌘ K", name: m.keyCommandK() } : { sign: m.keyCtrlK() }]],
    ...(creates ? [[m.keysNew(), [{ sign: "n" }]] satisfies [string, Key[]]] : []),
    [
      m.keysMove(),
      [
        { sign: "↑", name: m.keyUp() },
        { sign: "↓", name: m.keyDown() },
      ],
    ],
    [m.keysOpen(), [{ sign: m.keyEnter() }]],
    [m.keysClose(), [{ sign: m.keyEsc() }]],
    [m.keysShow(), [{ sign: "?" }]],
  ]);
</script>

<dialog bind:this={dialog} class="k-dialog k-confirm" aria-labelledby="{id}-h" onclose={onclosed}>
  <header><h2 id="{id}-h">{m.keysTitle()}</h2></header>
  <div class="body stack">
    <dl class="k-keys">
      {#each rows as [action, keys] (action)}
        <dt>{action}</dt>
        <dd>
          {#each keys as key, i (key.sign)}
            {#if i}<span class="or">{m.keysOr()}</span>{/if}
            <kbd>
              {#if key.name}<span aria-hidden="true">{key.sign}</span><span class="sr-only">{key.name}</span>
              {:else}{key.sign}{/if}
            </kbd>
          {/each}
        </dd>
      {/each}
    </dl>
    <p class="k-keys-note">{m.keysTyping()}</p>
  </div>
  <footer>
    <button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.keysDone()}</button>
  </footer>
</dialog>
