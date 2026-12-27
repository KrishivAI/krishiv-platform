<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The open files of the pipeline editor. A tablist with manual activation, as in the SQL editor: the arrow keys, Home
     and End move the focus, Enter or Space opens the tab, Delete closes it. The close mark is for the pointer. -->
<script lang="ts">
  import { tick } from "svelte";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import { indexAfterKey } from "#lib/sql/tabs.ts";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    tabs,
    active,
    panel,
    changed,
    onOpen,
    onClose,
  }: {
    tabs: readonly string[];
    active: string;
    /** The id of the panel with the open file. */
    panel: string;
    /** The paths with unsaved text. */
    changed: ReadonlySet<string>;
    onOpen: (path: string) => void;
    onClose: (path: string) => void;
  } = $props();

  const buttons: (HTMLButtonElement | undefined)[] = $state([]);
  let focusAt = $state<number | undefined>();
  const stop = $derived(focusAt !== undefined && focusAt < tabs.length ? focusAt : Math.max(0, tabs.indexOf(active)));

  // After Delete the focus goes to the tab that shows once the close has gone through.
  let refocus = false;
  $effect(() => {
    const i = tabs.indexOf(active);
    if (!refocus || i < 0) return;
    refocus = false;
    void tick().then(() => buttons[i]?.focus());
  });

  const nameOf = (path: string) => path.slice(path.lastIndexOf("/") + 1);

  function key(event: KeyboardEvent, i: number): void {
    const path = tabs[i];
    if (path === undefined) return;
    if (event.key === "Delete") {
      event.preventDefault();
      focusAt = undefined;
      refocus = true;
      onClose(path);
      return;
    }
    const next = indexAfterKey(i, tabs.length, event.key);
    if (next === null) return;
    event.preventDefault();
    focusAt = next;
    buttons[next]?.focus();
  }
</script>

<div class="sqlx-ftabs">
  <div class="sqlx-ftablist" role="tablist" aria-label={m.openFiles()}>
    {#each tabs as path, i (path)}
      <button
        bind:this={buttons[i]}
        id="{panel}-tab-{i}"
        role="tab"
        class="sqlx-ftab"
        aria-selected={path === active}
        aria-controls={path === active ? panel : undefined}
        aria-keyshortcuts="Delete"
        tabindex={i === stop ? 0 : -1}
        title={path}
        onclick={() => {
          focusAt = undefined;
          if (path !== active) onOpen(path);
        }}
        onkeydown={(e) => key(e, i)}
        onauxclick={(e) => {
          if (e.button !== 1) return;
          e.preventDefault();
          onClose(path);
        }}
      >
        <span class="nm">{nameOf(path)}</span>
        {#if changed.has(path)}<span aria-hidden="true">•</span><span class="sr-only">{m.fileChanged()}</span>{/if}
        <span
          class="x"
          aria-hidden="true"
          title={m.closeFile({ name: nameOf(path) })}
          onclick={(e) => {
            e.stopPropagation();
            onClose(path);
          }}
        >
          <Icon name="x" small />
        </span>
      </button>
    {/each}
  </div>
</div>
