<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The audit trail's search form: a draft that asks nothing until Search is pressed, because each search of other
     people's records is recorded. A change of the address (a link, Back) fills it again. -->
<script lang="ts">
  import Icon from "#lib/ui/Icon.svelte";
  import Field from "#lib/ui/Field.svelte";
  import * as m from "#lib/i18n/gen/audit.ts";
  import {
    NO_FILTERS,
    OUTCOMES,
    outcomeText,
    problemOf,
    searchOf,
    TIMES,
    type AuditFilters,
    type AuditTime,
  } from "./model.ts";

  let {
    filters,
    fixed = false,
    people,
    me,
    actions,
    onsearch,
  }: {
    filters: AuditFilters;
    /** The person is given by the page: no field for it, and Clear keeps it. */
    fixed?: boolean;
    /** The people the list offers, without the caller. Absent: the records name no person, so the field shows only
        when the address asks for one. */
    people?: { id: string; name: string }[] | undefined;
    me: { id: string; name: string } | undefined;
    actions: string[];
    onsearch: (next: AuditFilters) => void;
  } = $props();

  const id = $props.id();
  // svelte-ignore state_referenced_locally
  let draft = $state({ ...filters });
  let tried = $state(false);
  $effect(() => {
    draft = { ...filters };
    tried = false;
  });

  const TIME: Record<AuditTime, () => string> = {
    "1h": m.time1h,
    "24h": m.time24h,
    "7d": m.time7d,
    "30d": m.time30d,
    dates: m.timeDates,
  };
  const known = $derived(
    !draft.principal || draft.principal === me?.id || people?.some((p) => p.id === draft.principal),
  );
  const more = $derived(Boolean(filters.actor || filters.object_kind || filters.object_id));
  const problem = $derived(tried ? problemOf(draft, Date.now()) : "");

  function submit(e: SubmitEvent) {
    e.preventDefault();
    tried = true;
    if (!problemOf(draft, Date.now())) onsearch({ ...draft });
  }

  /** Empties the form; it searches only when the records shown are of another search. */
  function clear() {
    const none = { ...NO_FILTERS, principal: fixed ? filters.principal : "" };
    draft = { ...none };
    tried = false;
    if (searchOf(filters) !== searchOf(none)) onsearch(none);
  }
</script>

<form class="au-form" role="search" aria-label={m.filtersLabel()} onsubmit={submit}>
  <div class="au-fields">
    {#if !fixed && (people || filters.principal)}
      <div class="k-field">
        <label for="{id}-person">{m.person()}</label>
        <div class="k-select-wrap">
          <select id="{id}-person" class="k-select" bind:value={draft.principal}>
            <option value="">{m.personAll()}</option>
            {#if me}<option value={me.id}>{m.personMe({ name: me.name })}</option>{/if}
            {#each people ?? [] as p (p.id)}<option value={p.id}>{p.name}</option>{/each}
            {#if !known}<option value={draft.principal}>{draft.principal}</option>{/if}
          </select><Icon name="cd" small />
        </div>
      </div>
    {/if}
    <Field label={m.action()} id="{id}-action" help={m.actionHelp()}>
      {#snippet control(at)}
        <input
          {...at}
          class="k-input"
          list="{id}-actions"
          placeholder={m.actionAny()}
          autocomplete="off"
          autocapitalize="off"
          spellcheck="false"
          bind:value={draft.action}
        />
        <datalist id="{id}-actions">
          {#each actions as a (a)}<option value={a}></option>{/each}
        </datalist>
      {/snippet}
    </Field>
    <div class="k-field">
      <label for="{id}-outcome">{m.outcome()}</label>
      <div class="k-select-wrap">
        <select id="{id}-outcome" class="k-select" bind:value={draft.outcome}>
          <option value="">{m.outcomeAny()}</option>
          {#each OUTCOMES as o (o)}<option value={o}>{outcomeText(o)}</option>{/each}
        </select><Icon name="cd" small />
      </div>
    </div>
    <div class="k-field">
      <label for="{id}-time">{m.time()}</label>
      <div class="k-select-wrap">
        <select id="{id}-time" class="k-select" bind:value={draft.time}>
          {#each TIMES as t (t)}<option value={t}>{TIME[t]()}</option>{/each}
        </select><Icon name="cd" small />
      </div>
    </div>
    {#if draft.time === "dates"}
      <div class="k-field" class:k-field--error={problem}>
        <label for="{id}-from">{m.from()}</label>
        <input
          id="{id}-from"
          class="k-input"
          type="date"
          aria-invalid={problem ? "true" : undefined}
          aria-describedby={problem ? `${id}-dates` : undefined}
          bind:value={draft.from}
        />
        {#if problem}<span class="k-field-msg" id="{id}-dates" role="alert">{problem}</span>{/if}
      </div>
      <div class="k-field" class:k-field--error={problem}>
        <label for="{id}-to">{m.to()}</label>
        <input
          id="{id}-to"
          class="k-input"
          type="date"
          aria-invalid={problem ? "true" : undefined}
          aria-describedby={problem ? `${id}-dates` : undefined}
          bind:value={draft.to}
        />
      </div>
    {/if}
  </div>
  <details class="au-more" open={more}>
    <summary>{m.more()}</summary>
    <div class="au-fields">
      <div class="k-field">
        <label for="{id}-kind">{m.objectKind()}</label>
        <input id="{id}-kind" class="k-input" autocapitalize="off" spellcheck="false" bind:value={draft.object_kind} />
      </div>
      <div class="k-field">
        <label for="{id}-object">{m.objectId()}</label>
        <input id="{id}-object" class="k-input" autocapitalize="off" spellcheck="false" bind:value={draft.object_id} />
      </div>
      <div class="k-field">
        <label for="{id}-agent">{m.agent()}</label>
        <input id="{id}-agent" class="k-input" autocapitalize="off" spellcheck="false" bind:value={draft.actor} />
      </div>
    </div>
  </details>
  <div class="au-buttons">
    <button type="submit" class="k-btn k-btn--primary">{m.search()}</button>
    <button type="button" class="k-btn" onclick={clear}>{m.clear()}</button>
  </div>
</form>
