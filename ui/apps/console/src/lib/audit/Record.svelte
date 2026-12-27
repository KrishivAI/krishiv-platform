<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One audit record in a dialog, from the row already read (reading it again would leave one more record). The parts
     the server withholds (the chain, the program of another person) are left out, never shown as empty. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/audit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import {
    jsonText,
    NO_FILTERS,
    objectHistory,
    objectName,
    outcomeText,
    outcomeTone,
    partyName,
    timeText,
    valueText,
    whoText,
    type AuditEntry,
    type AuditFilters,
  } from "./model.ts";

  let {
    entry,
    names,
    onclose,
    onsearch,
    personHref,
  }: {
    /** The open record: the address names it, so only the address opens and closes the dialog. */
    entry: AuditEntry | undefined;
    /** Today's names of people and teams, by id. */
    names: ReadonlyMap<string, string>;
    /** The person closed the dialog. */
    onclose: () => void;
    onsearch: (next: AuditFilters) => void;
    /** The page of a person, if there is one the reader may open. */
    personHref?: ((id: string) => string | undefined) | undefined;
  } = $props();

  const id = $props.id();
  let dialog: HTMLDialogElement | undefined = $state();
  $effect(() => {
    if (!dialog) return;
    if (entry && !dialog.open) dialog.showModal();
    else if (!entry && dialog.open) dialog.close();
  });

  const facts = $derived.by((): [string, string][] => {
    const e = entry;
    if (!e) return [];
    const object = e.object ? [e.object.kind, objectName(e, names), e.object.id].filter(Boolean).join(" · ") : "";
    const all: [string, string | null | undefined][] = [
      [m.colTime(), timeText(e.at, locale(), true)],
      [m.colPerson(), e.principal?.name ? `${e.principal.name} · ${e.principal.id}` : whoText(e)],
      [m.agent(), e.actor && (e.actor.name ? `${e.actor.name} · ${e.actor.id}` : e.actor.id)],
      [m.onBehalfOf(), e.on_behalf_of],
      [m.colObject(), object],
      [m.privilege(), e.privilege],
      [m.reason(), e.reason_class],
      [m.repeated(), (e.repeat_count ?? 1) > 1 ? m.times({ count: e.repeat_count ?? 1 }) : ""],
      [m.source(), e.source === "engine" ? m.sourceEngine() : m.platform()],
      [m.client(), e.client],
      [m.clientIp(), e.client_ip],
      [m.userAgent(), e.user_agent],
      [m.token(), e.token_id],
      [m.compute(), e.compute_id],
      [m.query(), e.query_id],
      [m.support(), e.support_id],
      [m.recordId(), e.id],
    ];
    return all.filter((f): f is [string, string] => Boolean(f[1]));
  });
  const person = $derived(entry?.principal && personHref?.(entry.principal.id));
  const chain = $derived(jsonText(entry?.chain));
  const details = $derived(jsonText(entry?.details));
</script>

<dialog
  bind:this={dialog}
  class="k-dialog au-dialog"
  aria-labelledby="{id}-h"
  onclose={() => {
    // Without an entry the address closed it, and there is nothing left to tell.
    if (entry && !dialog?.open) onclose();
  }}
>
  {#if entry}
    {@const e = entry}
    <header>
      <h2 id="{id}-h" class="au-wrap">{e.action}</h2>
      <span class="k-badge {outcomeTone(e.outcome)}">{outcomeText(e.outcome)}</span>
    </header>
    <div class="body">
      <dl class="au-dl">
        {#each facts as [name, value] (name)}<dt>{name}</dt>
          <dd>
            {#if person && name === m.colPerson()}
              <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- the page resolved it -->
              <a href={person}>{value}</a>
            {:else}{value}{/if}
          </dd>{/each}
      </dl>
      {#if e.changes.length > 0}
        <h3>{m.changes()}</h3>
        <dl class="au-changes">
          {#each e.changes as c (c.field)}
            <dt>{c.field}</dt>
            <dd>
              <span class="au-side">{m.changeFrom()}</span>
              <span class="au-value">{valueText(c.from)}</span>
              <span class="au-side">{m.changeTo()}</span>
              <span class="au-value">{valueText(c.to)}</span>
            </dd>
          {/each}
        </dl>
      {/if}
      {#if chain}
        <h3>{m.chain()}</h3>
        <pre class="au-json">{chain}</pre>
      {/if}
      {#if details}
        <h3>{m.details()}</h3>
        <pre class="au-json">{details}</pre>
      {/if}
    </div>
    <footer>
      {#if e.object?.id}
        {@const o = e.object}
        <button type="button" class="k-btn k-btn--sm" onclick={() => onsearch(objectHistory(o.kind, o.id ?? ""))}>
          {m.objectHistory()}
        </button>
      {/if}
      {#if e.principal}
        {@const p = e.principal}
        <button
          type="button"
          class="k-btn k-btn--sm"
          title={partyName(p)}
          onclick={() => onsearch({ ...NO_FILTERS, principal: p.id, time: "7d" })}
        >
          {m.onlyPerson()}
        </button>
      {/if}
      <button
        type="button"
        class="k-btn k-btn--sm"
        onclick={() => onsearch({ ...NO_FILTERS, action: e.action, time: "7d" })}
      >
        {m.onlyAction()}
      </button>
      <button type="button" class="k-btn k-btn--primary k-btn--sm" onclick={() => dialog?.close()}>
        {m.close()}
      </button>
    </footer>
  {/if}
</dialog>
