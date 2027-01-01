<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The audit log's find box. The server has no search by words, so what is typed lists what the log can be narrowed
     to: a person, a table, a kind of change, or a result. Choosing one shows only its records. -->
<script lang="ts">
  import { useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/audit.ts";
  import { loadPart } from "#lib/nav.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { outcomeText, type AuditFilters } from "./model.ts";
  import type { Words } from "./words.svelte.ts";

  type Named = { id: string; name: string };
  let {
    people,
    me,
    ws,
    say,
    actions,
    onpick,
  }: {
    /** Absent: no person is offered. */
    people?: readonly Named[] | undefined;
    me?: Named | undefined;
    /** The workspace whose tables and other things are offered. */
    ws?: string | undefined;
    /** Until the words are there no kind of change is offered. */
    say?: Words | undefined;
    actions: readonly string[];
    /** `name`: what the chosen id is called. */
    onpick: (change: Partial<AuditFilters>, name: string) => void;
  } = $props();

  interface Option {
    readonly id: string;
    readonly text: string;
    /** At its right: what kind of thing it is. */
    readonly kind?: string;
    readonly change: Partial<AuditFilters>;
  }

  /** As many of each group as a person looks through. */
  const MOST = 6;
  /** How long the typing rests before the server is asked. */
  const REST_MS = 200;
  const uid = $props.id();
  const client = useQueryClient();
  const label = $derived(people ? (ws ? m.find() : m.findOrg()) : m.findOne());

  /** The box's name does not fit in it on a phone, where a hint that is cut says less than a short one. */
  let width = $state(innerWidth);
  const hint = $derived(people && ws && width < 600 ? m.findShort() : label);

  let text = $state("");
  let open = $state(false);
  let active = $state(0);
  const typed = $derived(text.trim().toLocaleLowerCase());
  let things = $state.raw<{ q: string; items: readonly Option[] }>();

  $effect(() => {
    const [q, at] = [typed, ws];
    if (!at || q.length < 2) return;
    let stale = false;
    const answer = (items: readonly Option[]) => {
      if (!stale) things = { q, items };
    };
    const find = async () => {
      const { kindWord, searchQuery } = await loadPart(() => import("#lib/catalog/namesearch.ts"));
      const found = await client.fetchQuery(searchQuery(at, q));
      return found.items.slice(0, MOST).map((i) => ({
        id: i.id,
        text: i.full_name,
        kind: kindWord(i.kind),
        change: { object_kind: "", object_id: i.id },
      }));
    };
    // When it fails the other groups still help.
    const timer = setTimeout(() => void find().then(answer, () => answer([])), REST_MS);
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  });
  const asking = $derived(Boolean(ws) && typed.length >= 2 && things?.q !== typed);

  const changes = $derived.by((): Option[] => {
    const all = say ? actions.map((action) => ({ id: action, text: say.actionText(action), change: { action } })) : [];
    const times = Map.groupBy(all, (o) => o.text);
    return all.map((o) => ((times.get(o.text)?.length ?? 0) > 1 ? { ...o, kind: o.id } : o));
  });
  const groups = $derived.by(() => {
    const persons: Option[] = [
      ...(me ? [{ id: me.id, text: m.me({ name: me.name }), change: { principal: me.id } }] : []),
      ...(people ?? []).map((p) => ({ id: p.id, text: p.name, change: { principal: p.id } })),
    ];
    const results: Option[] = (["denied", "failed"] as const).map((outcome) => ({
      id: outcome,
      text: say?.heading({ outcome }) ?? outcomeText(outcome),
      change: { outcome },
    }));
    const has = (o: Option) =>
      o.text.toLocaleLowerCase().includes(typed) || (o.change.action?.includes(typed) ?? false);
    // Before anything is typed: the two questions a person asks most.
    const all: { name: string; items: readonly Option[] }[] = typed
      ? [
          { name: m.groupPeople(), items: people ? persons.filter(has) : [] },
          { name: m.groupThings(), items: things?.q === typed ? things.items : [] },
          { name: m.groupChanges(), items: changes.filter(has) },
          { name: m.groupResults(), items: results.filter(has) },
        ]
      : [
          { name: m.groupResults(), items: results },
          { name: m.groupPeople(), items: people ? persons.slice(0, me ? 1 : 0) : [] },
        ];
    let from = 0;
    return all.flatMap(({ name, items }) => {
      if (items.length === 0) return [];
      const group = { name, from, items: items.slice(0, MOST) };
      from += group.items.length;
      return [group];
    });
  });
  const options = $derived(groups.flatMap((g) => g.items));
  const at = $derived(Math.min(active, Math.max(options.length - 1, 0)));

  function choose(option: Option) {
    text = "";
    open = false;
    active = 0;
    onpick(option.change, option.text);
  }

  function onkeydown(e: KeyboardEvent) {
    if (e.isComposing) return;
    if (e.key === "Escape" && open) {
      // The first Escape is the list's, the next one the open record's.
      e.preventDefault();
      open = false;
    } else if (e.key === "Enter" && open) {
      e.preventDefault();
      const option = options[at];
      if (option) choose(option);
    } else if ((e.key === "ArrowDown" || e.key === "ArrowUp") && options.length > 0) {
      e.preventDefault();
      if (!open) open = true;
      else active = (at + (e.key === "ArrowDown" ? 1 : options.length - 1)) % options.length;
      document.getElementById(`${uid}-${active}`)?.scrollIntoView({ block: "nearest" });
    }
  }
</script>

<svelte:window bind:innerWidth={width} />

<div class="k-input-icon au-find">
  <Icon name="search" />
  <input
    class="k-input"
    type="text"
    role="combobox"
    aria-label={label}
    placeholder={hint}
    aria-expanded={open && options.length > 0}
    aria-controls="{uid}-list"
    aria-autocomplete="list"
    aria-activedescendant={open && options.length > 0 ? `${uid}-${at}` : undefined}
    autocomplete="off"
    autocapitalize="off"
    spellcheck="false"
    value={text}
    oninput={(e) => {
      text = e.currentTarget.value;
      active = 0;
      open = true;
    }}
    onclick={() => (open = true)}
    onblur={() => (open = false)}
    {onkeydown}
  />
  <div class="k-menu au-pop" hidden={!open}>
    <div id="{uid}-list" role="listbox" aria-label={label}>
      {#each groups as group (group.name)}
        <div role="group" aria-label={group.name}>
          <p class="au-group" aria-hidden="true">{group.name}</p>
          {#each group.items as option, i (option.id)}
            <!-- The keys are the field's: it keeps the focus while the rows are chosen. -->
            <!-- svelte-ignore a11y_click_events_have_key_events -->
            <div
              class="au-option"
              id="{uid}-{group.from + i}"
              role="option"
              tabindex="-1"
              aria-selected={group.from + i === at}
              onpointerdown={(e) => e.preventDefault()}
              onclick={() => choose(option)}
            >
              <span>{option.text}</span>
              {#if option.kind}<span class="kind">{option.kind}</span>{/if}
            </div>
          {/each}
        </div>
      {/each}
    </div>
    <p class="au-note" role="status">
      {#if open}{asking ? m.findAsking() : options.length === 0 ? m.findNone() : ""}{/if}
    </p>
  </div>
</div>
