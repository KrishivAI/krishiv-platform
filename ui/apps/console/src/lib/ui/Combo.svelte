<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A field that finds one thing of many by its name, in a form: what is typed lists what matches, and one of those is
     chosen. Typing on lets go of the choice, so the form never sends another thing than the one named in the field. -->
<script lang="ts" generics="T extends { id: string; name: string }">
  import { untrack } from "svelte";
  import * as m from "#lib/i18n/gen/states.ts";
  import Field from "./Field.svelte";
  import Icon from "./Icon.svelte";

  let {
    label,
    help,
    hint,
    error,
    placeholder,
    picked = $bindable(),
    text = $bindable(untrack(() => picked?.name ?? "")),
    disabled = false,
    find,
    word,
  }: {
    label: string;
    help?: string;
    hint?: string | undefined;
    error?: string | undefined;
    placeholder?: string;
    picked?: T | undefined;
    /** What is typed; it may be something that was not chosen from the list. */
    text?: string;
    disabled?: boolean;
    /** What matches `q`, best first; `more` when there are others. */
    find: (q: string) => Promise<{ items: readonly T[]; more: boolean }>;
    /** What a row says at its right. */
    word: (item: T) => string;
  } = $props();

  const uid = $props.id();
  /** How long the typing rests before the server is asked. */
  const REST_MS = 180;
  const typed = $derived(text.trim());
  let open = $state(false);
  let active = $state(0);
  let found = $state.raw<{ q: string; items: readonly T[]; more: boolean; failed?: boolean }>();
  const asked = $derived(typed !== "" && picked === undefined);
  const items = $derived(asked && found?.q === typed ? found.items : []);
  const shown = $derived(open && asked);
  const note = $derived.by(() => {
    if (found?.q !== typed) return m.comboSearching();
    if (found.failed) return m.comboFailed();
    if (found.items.length === 0) return m.comboNone();
    return found.more ? m.comboMore() : "";
  });

  $effect(() => {
    if (!asked) return;
    const q = typed;
    let stale = false;
    const timer = setTimeout(() => {
      find(q).then(
        (answer) => {
          if (stale) return;
          active = 0;
          found = { q, ...answer };
        },
        () => {
          if (!stale) found = { q, items: [], more: false, failed: true };
        },
      );
    }, REST_MS);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  });

  function choose(item: T) {
    picked = item;
    text = item.name;
    open = false;
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.isComposing) return;
    if (e.key === "Escape" && shown) {
      // The first Escape is the list's, the next one the window's.
      e.preventDefault();
      open = false;
    } else if (e.key === "Enter" && shown) {
      e.preventDefault();
      const item = items[active];
      if (item) choose(item);
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && items.length > 0) {
      e.preventDefault();
      if (!shown) open = true;
      else active = (active + (e.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
      document.getElementById(`${uid}-${active}`)?.scrollIntoView({ block: "nearest" });
    }
  }
</script>

<Field {label} {...help && { help }} {...hint && { hint }} {...error && { error }}>
  {#snippet control(at)}
    <div class="combo">
      <input
        class="k-input"
        type="text"
        role="combobox"
        aria-expanded={shown && items.length > 0}
        aria-controls="{uid}-list"
        aria-autocomplete="list"
        aria-activedescendant={shown && items.length > 0 ? `${uid}-${active}` : undefined}
        {placeholder}
        {disabled}
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        {...at}
        value={text}
        oninput={(e) => {
          text = e.currentTarget.value;
          picked = undefined;
          open = true;
        }}
        onblur={() => (open = false)}
        {onkeydown}
      />
      <Icon name="search" small />
      <div class="k-menu pop" hidden={!shown}>
        <ul id="{uid}-list" role="listbox" aria-label={label}>
          {#each items as item, i (item.id)}
            <!-- The keys are the field's: it keeps the focus while the rows are chosen. -->
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <li
              id="{uid}-{i}"
              role="option"
              aria-selected={i === active}
              onpointerdown={(e) => e.preventDefault()}
              onclick={() => choose(item)}
            >
              <span class="name">{item.name}</span>
              <span class="kind">{word(item)}</span>
            </li>
          {/each}
        </ul>
        <p class="note" role="status">{shown ? note : ""}</p>
      </div>
    </div>
  {/snippet}
</Field>

<style>
  .combo {
    position: relative;
  }
  .combo input {
    width: 100%;
    padding-inline-end: 34px;
    text-overflow: ellipsis;
  }
  .combo > :global(svg) {
    position: absolute;
    inset-block-start: 50%;
    inset-inline-end: 12px;
    color: var(--muted);
    pointer-events: none;
    transform: translateY(-50%);
  }
  .pop {
    position: absolute;
    z-index: 20;
    top: calc(100% + 4px);
    left: 0;
    width: max(100%, min(320px, 80vw));
    max-height: 14rem;
    overflow-y: auto;
  }
  .pop[hidden] {
    display: none;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: flex;
    gap: var(--space-3);
    align-items: center;
    justify-content: space-between;
    min-height: 40px;
    padding: 4px 10px;
    border-radius: 6px;
    cursor: pointer;
  }
  li:hover,
  li[aria-selected="true"] {
    background: var(--surface-2);
  }
  .name {
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .kind,
  .note {
    color: var(--muted);
    font-size: 12px;
  }
  .kind {
    flex: none;
  }
  .note {
    margin: 0;
    padding: 6px 10px;
  }
  .note:empty {
    display: none;
  }
</style>
