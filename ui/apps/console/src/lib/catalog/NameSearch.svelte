<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The catalog's one search field, beside the tree where there is one and under the title on a phone: part of a name lists what holds it, and Enter opens the marked row. A text the search
     has not answered for goes to the lookup by whole name, whose alias rules are the server's. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { goto } from "$app/navigation";
  import { useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as p from "#lib/i18n/gen/palette.ts";
  import { consolePath } from "#lib/nav.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { addressOf, PAGE_PREFIX } from "./address.ts";
  import { type Found, REST_MS, watchFound } from "./namesearch.ts";
  import { lookupQuery, nameParts } from "./objects.ts";

  let { ws }: { ws: string } = $props();
  const uid = $props.id();
  const client = useQueryClient();

  let name = $state("");
  const typed = $derived(name.trim());
  let open = $state(false);
  let active = $state(0);
  let found: Found | undefined = $state.raw();
  let finding = $state(false);
  let findError = $state<unknown>();
  const notFound = $derived(findError instanceof ApiError && findError.status === 404);
  // Only the answer to the text in the field may be opened.
  const answered = $derived(found?.q === typed && found.state === "done" ? found : undefined);
  const items = $derived(answered?.items ?? []);
  const shown = $derived(open && typed !== "" && !findError);
  const note = $derived.by(() => {
    if (found?.q !== typed || found.state === "asking") return p.paletteSearching();
    if (found.state === "failed") return p.paletteSearchFailed();
    if (found.items.length === 0) return p.nameSearchNone({ q: typed });
    return found.more ? p.paletteMore() : undefined;
  });

  $effect(() => {
    const [space, text] = [ws, typed];
    if (text === "") {
      found = undefined;
      return;
    }
    let stop: (() => void) | undefined;
    const timer = setTimeout(() => {
      stop = watchFound(client, space, text, (now) => {
        if (untrack(() => found?.q) !== now.q) active = 0;
        found = now;
      });
    }, REST_MS);
    return () => {
      clearTimeout(timer);
      stop?.();
    };
  });

  const openPath = async (path: string) => {
    open = false;
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- `consolePath` adds the base
    await goto(consolePath(path));
  };

  async function find() {
    if (typed === "" || typed.startsWith(PAGE_PREFIX) || finding) return;
    const marked = items[active];
    if (marked) return openPath(marked.path);
    finding = true;
    findError = undefined;
    try {
      const hit = (await client.fetchQuery({ ...lookupQuery(ws, typed), retry: false })).items[0];
      if (hit) await openPath(addressOf(ws, ...nameParts(hit.full_name)));
    } catch (e) {
      findError = e;
    } finally {
      finding = false;
    }
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.isComposing) return;
    if (e.key === "Escape" && shown) {
      e.preventDefault();
      open = false;
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && items.length > 0) {
      e.preventDefault();
      if (!shown) open = true;
      else active = (active + (e.key === "ArrowDown" ? 1 : items.length - 1)) % items.length;
      document.getElementById(`${uid}-${active}`)?.scrollIntoView({ block: "nearest" });
    }
  }
</script>

<form
  class="n-find"
  role="search"
  aria-label={m.explorerTitle()}
  onsubmit={(e) => {
    e.preventDefault();
    void find();
  }}
>
  <label class="sr-only" for="{uid}-name">{m.findLabel()}</label>
  <div class="n-field">
    <input
      id="{uid}-name"
      class="k-input"
      type="text"
      role="combobox"
      aria-expanded={shown && items.length > 0}
      aria-controls="{uid}-list"
      aria-autocomplete="list"
      aria-activedescendant={shown && items.length > 0 ? `${uid}-${active}` : undefined}
      placeholder={p.nameSearchPlaceholder()}
      autocomplete="off"
      autocapitalize="off"
      enterkeyhint="go"
      spellcheck="false"
      bind:value={name}
      oninput={() => {
        open = true;
        findError = undefined;
      }}
      onblur={() => (open = false)}
      {onkeydown}
    />
    <div class="k-menu n-pop" hidden={!shown}>
      <ul id="{uid}-list" role="listbox" aria-label={p.nameSearchList()}>
        {#each items as item, i (item.id)}
          <!-- The keys are the field's: it keeps the focus while the rows are chosen. -->
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <li
            id="{uid}-{i}"
            role="option"
            aria-selected={i === active}
            onpointerdown={(e) => e.preventDefault()}
            onclick={() => openPath(item.path)}
          >
            <span class="name">{item.label}</span>
            <span class="kind">{item.kind}</span>
          </li>
        {/each}
      </ul>
      <p class="note" role="status">{shown ? (note ?? "") : ""}</p>
    </div>
  </div>
  <button class="k-btn k-btn--icon" type="submit" aria-label={m.findGo()} disabled={finding || typed === ""}>
    <Icon name="search" />
  </button>
</form>
{#if notFound}
  <p class="none" role="alert">{m.findNone({ name: typed })}</p>
{:else if findError}
  <ErrorState read error={findError} onRetry={find} />
{/if}

<style>
  .n-find {
    display: flex;
    gap: var(--space-2);
  }
  .n-field {
    position: relative;
    flex: 1;
    min-width: 0;
  }
  .n-field input {
    width: 100%;
  }
  .n-pop {
    position: absolute;
    z-index: 20;
    top: calc(100% + 4px);
    right: 0;
    left: 0;
    max-height: min(24rem, 60vh);
    overflow-y: auto;
  }
  .n-pop[hidden] {
    display: none;
  }
  .none {
    margin: var(--space-2) 0 0;
    overflow-wrap: anywhere;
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
