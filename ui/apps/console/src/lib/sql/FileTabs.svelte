<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The SQL editor's file tabs (wireframe sql-editor.html; UI1-5b): one tab per open file of My
     files, or the new query. A tablist with manual activation: the arrow keys, Home and End move the focus, Enter or
     Space opens the tab (a file read, so not on every arrow press), Delete closes it. The close mark is for the
     pointer, as is the middle button; the keyboard closes with Delete. "+" opens a new query, and after a close the
     reopen button (Alt Shift T, also while the row is not shown: the browsers keep Ctrl Shift T for their own tabs) brings the last one back. -->
<script lang="ts">
  import { tick } from "svelte";
  import * as m from "#lib/i18n/gen/sql.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { indexAfterKey, DRAFT } from "./tabs.ts";

  let {
    tabs,
    active,
    canReopen,
    nameOf,
    onOpen,
    onClose,
    onReopen,
    onAlone,
  }: {
    tabs: readonly string[];
    active: string;
    canReopen: boolean;
    /** What a tab is called. */
    nameOf: (path: string) => string;
    onOpen: (path: string) => void;
    onClose: (path: string) => void;
    onReopen: () => void;
    /** Delete closed all but one tab, so the row went and the focus with it. */
    onAlone: () => void;
  } = $props();

  const buttons: (HTMLButtonElement | undefined)[] = $state([]);
  // The tab that holds the focus stop: the open one, until the arrow keys move it.
  let focusAt = $state<number | undefined>();
  const stop = $derived(focusAt !== undefined && focusAt < tabs.length ? focusAt : Math.max(0, tabs.indexOf(active)));

  // After Delete the focus goes to the tab that shows once the close has gone through (it may open another file).
  let refocus = false;
  $effect(() => {
    const i = tabs.indexOf(active);
    if (!refocus || i < 0) return;
    refocus = false;
    void tick().then(() => (tabs.length > 1 ? buttons[i]?.focus() : onAlone()));
  });

  const label = (t: string) => nameOf(t);

  function key(event: KeyboardEvent, i: number): void {
    const t = tabs[i];
    if (t === undefined) return;
    if (event.key === "Delete") {
      event.preventDefault();
      focusAt = undefined;
      refocus = true;
      onClose(t);
      return;
    }
    const next = indexAfterKey(i, tabs.length, event.key);
    if (next === null) return;
    event.preventDefault();
    focusAt = next;
    buttons[next]?.focus();
  }

  function open(t: string): void {
    focusAt = undefined;
    if (t !== active) onOpen(t);
  }

  function windowKey(event: KeyboardEvent): void {
    // `code`, not `key`: on a Mac, Alt Shift T types a character.
    if (!event.altKey || !event.shiftKey || event.ctrlKey || event.metaKey || event.code !== "KeyT") return;
    event.preventDefault();
    if (canReopen) onReopen();
  }
</script>

<svelte:window onkeydown={windowKey} />

<!-- One open query is named by the page's heading alone. -->
{#if tabs.length > 1}
  <div class="sqlx-ftabs">
    <div class="sqlx-ftablist" role="tablist" aria-label={m.openQueries()}>
      {#each tabs as t, i (t)}
        <button
          bind:this={buttons[i]}
          id="sqlx-ftab-{i}"
          role="tab"
          class="sqlx-ftab"
          aria-selected={t === active}
          aria-controls={t === active ? "sqlx-file-panel" : undefined}
          aria-keyshortcuts="Delete"
          tabindex={i === stop ? 0 : -1}
          title={t === DRAFT ? undefined : t}
          onclick={() => open(t)}
          onkeydown={(e) => key(e, i)}
          onauxclick={(e) => {
            if (e.button !== 1) return;
            e.preventDefault();
            onClose(t);
          }}
        >
          <Icon name="code" small /><span class="nm">{label(t)}</span>
          <span
            class="x"
            aria-hidden="true"
            title={m.closeTab({ name: label(t) })}
            onclick={(e) => {
              e.stopPropagation();
              onClose(t);
            }}
          >
            <Icon name="x" small />
          </span>
        </button>
      {/each}
    </div>
    <button
      class="k-btn k-btn--icon"
      aria-label={m.newQueryTabLabel()}
      title={m.newQueryTabLabel()}
      onclick={() => open(DRAFT)}
    >
      <Icon name="plus" small />
    </button>
    {#if canReopen}
      <button
        class="k-btn k-btn--icon"
        aria-label={m.reopenTab()}
        title={`${m.reopenTab()} (${m.reopenKey()})`}
        aria-keyshortcuts="Alt+Shift+T"
        onclick={onReopen}
      >
        <Icon name="hist" small />
      </button>
    {/if}
  </div>
{/if}
