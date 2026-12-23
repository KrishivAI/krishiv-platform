<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The cleanup settings of a table (on its Health tab) or of a workspace (in its settings): each with the value that
     applies, where it is set and its bounds. Empty, or the first choice of a list, inherits. Turning on the deletion
     of orphan files asks first. A `412` reads the settings again and keeps what was typed. Whoever may not see the
     settings gets no panel; whoever may only read them gets no form. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { catalogKeys } from "#lib/catalog/keys.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { isNotServed } from "#lib/frame/absence.ts";
  import * as m from "#lib/i18n/gen/maintenance.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import {
    type FlagKey,
    flagOf,
    type Key,
    maintenanceQuery,
    type NumberKey,
    NUMBERS,
    numberOf,
    ownTexts,
    parseNumber,
    saveMaintenance,
    turnsOrphansOn,
    updateOf,
  } from "./model.ts";

  /** Without `table`, the workspace's own settings. */
  let { ws, table }: { ws: string; table?: string } = $props();

  const level = $derived(table === undefined ? "workspace" : "table");
  const q = createQuery(() => maintenanceQuery(ws, table));
  const s = $derived(q.data);
  const hidden = $derived(isNotServed(q.error) || (q.error instanceof ApiError && q.error.status === 403));
  const client = useQueryClient();
  const id = $props.id();

  let edits = $state<Partial<Record<Key, string>>>({});
  // The version the first edit was made on: a refresh from elsewhere must not let a save pass over a change nobody saw.
  let based = $state<number>();
  let problems = $state<Partial<Record<Key, string>>>({});
  let general = $state("");
  let done = $state("");
  let asking = $state(false);
  let form = $state<HTMLFormElement>();
  let status = $state<HTMLElement>();

  const own = $derived(s ? ownTexts(s, level) : undefined);
  const texts = $derived(own ? { ...own, ...edits } : undefined);
  const dirty = $derived(own !== undefined && Object.entries(edits).some(([k, text]) => text !== own[k as Key]));

  const SOURCE = { default: m.sourceDefault, workspace: m.sourceWorkspace, table: m.sourceTable };
  const LABEL = {
    expiry: m.expiry,
    keepDays: m.keepDays,
    keepLast: m.keepLast,
    orphans: m.orphans,
    olderThan: m.olderThan,
  };
  const word = (on: boolean) => (on ? m.on() : m.off());
  const inherit = (on: boolean) =>
    level === "table" ? m.asWorkspace({ value: word(on) }) : m.asDefault({ value: word(on) });

  function type(key: Key, text: string) {
    based ??= s?.version;
    if (text === own?.[key]) delete edits[key];
    else edits[key] = text;
    settle();
    delete problems[key];
    done = "";
  }
  /** Drops the edits that change nothing: kept, a later save would put them over what someone else set since. */
  function settle() {
    for (const key of Object.keys(edits) as Key[]) if (edits[key] === own?.[key]) delete edits[key];
    if (Object.keys(edits).length === 0) based = undefined;
  }
  function reset() {
    edits = {};
    based = undefined;
    problems = {};
    general = "";
    done = "";
  }

  const save = createMutation(() => ({
    mutationFn: async () => {
      if (!s || !texts) throw new Error("no settings");
      return saveMaintenance(ws, table, based ?? s.version, updateOf(s, texts));
    },
    onSuccess: async (next) => {
      client.setQueryData(maintenanceQuery(ws, table).queryKey, next);
      // The tables inherit from the workspace: those that were read are read again.
      if (table === undefined) void client.invalidateQueries({ queryKey: catalogKeys.maintenanceAll(ws) });
      reset();
      asking = false;
      done = m.saved();
      await tick(); // the button is disabled now: focus goes to what it did
      status?.focus();
    },
    onError: async (error) => {
      if (error instanceof ApiError && error.status === 412) {
        const read = await q.refetch();
        // A failed read leaves the old data and its version, so the next save is refused and reads again.
        if (read.isSuccess) {
          based = read.data.version;
          settle();
          general = m.stale();
        } else general = m.staleUnread();
      } else {
        general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
      }
      asking = false;
    },
  }));

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!s || !texts || !dirty) return;
    general = "";
    done = "";
    problems = {};
    for (const key of NUMBERS) {
      const { floor, ceiling } = numberOf(s, key);
      if (parseNumber(s, key, texts[key]) === undefined) problems[key] = m.outOfRange({ floor, ceiling });
    }
    if (Object.keys(problems).length > 0) {
      await tick();
      form?.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
    } else if (turnsOrphansOn(s, texts)) asking = true;
    else save.mutate();
  }
</script>

{#snippet flag(key: FlagKey, help?: string)}
  {#if s && texts}
    {@const f = flagOf(s, key)}
    <div class="k-field">
      <label for="{id}-{key}">{LABEL[key]()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-{key}"
          class="k-select"
          value={texts[key]}
          onchange={(e) => type(key, e.currentTarget.value)}
          aria-describedby="{id}-{key}-h"
        >
          <option value="">{inherit(f.inherited)}</option>
          <option value="on">{m.on()}</option>
          <option value="off">{m.off()}</option>
        </select>
        <Icon name="cd" small />
      </span>
      <p class="help" id="{id}-{key}-h">
        {m.now({ value: word(f.value), source: SOURCE[f.source]() })}
        {help}
      </p>
    </div>
  {/if}
{/snippet}

{#snippet number(key: NumberKey)}
  {#if s && texts}
    {@const n = numberOf(s, key)}
    <div class="k-field" class:k-field--error={problems[key]}>
      <label for="{id}-{key}">{LABEL[key]()}</label>
      <input
        id="{id}-{key}"
        class="k-input"
        inputmode="numeric"
        autocomplete="off"
        value={texts[key]}
        oninput={(e) => type(key, e.currentTarget.value)}
        aria-invalid={problems[key] ? "true" : undefined}
        aria-describedby={problems[key] ? `${id}-${key}-h ${id}-${key}-e` : `${id}-${key}-h`}
      />
      <p class="help" id="{id}-{key}-h">
        {m.now({ value: n.value, source: SOURCE[n.source]() })}
        {m.range({ floor: n.floor, ceiling: n.ceiling, inherited: n.inherited })}
      </p>
      {#if problems[key]}<p class="k-field-msg" id="{id}-{key}-e">{problems[key]}</p>{/if}
    </div>
  {/if}
{/snippet}

{#snippet fact(key: Key, value: string | number, source: keyof typeof SOURCE)}
  <div>
    <dt>{LABEL[key]()}</dt>
    <dd>{m.now({ value, source: SOURCE[source]() })}</dd>
  </div>
{/snippet}

{#if !hidden}
  <section class="k-panel mt-panel" aria-labelledby="{id}-t">
    <div class="k-panel-head">
      {#if level === "table"}<h3 id="{id}-t">{m.title()}</h3>{:else}<h2 id="{id}-t">{m.title()}</h2>{/if}
    </div>
    <div class="k-panel-body stack">
      {#if s && !s.applies}
        <p>{m.notCleaned()}</p>
      {:else if s}
        <p class="muted">{level === "table" ? m.tableIntro() : m.workspaceIntro()}</p>
        <p class="muted">{m.notRunning()}</p>
        {#if s.can_change}
          <form class="stack" aria-label={m.title()} novalidate bind:this={form} onsubmit={submit}>
            {#if general}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>{/if}
            <fieldset class="stack" disabled={save.isPending}>
              {@render flag("expiry")}
              {@render number("keepDays")}
              {@render number("keepLast")}
              {@render flag("orphans", m.orphansHelp())}
              {@render number("olderThan")}
            </fieldset>
            {#if done}<div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={status}>
                <Icon name="check" />{done}
              </div>{/if}
            <div class="row">
              <span class="spacer"></span>
              <button class="k-btn" type="button" disabled={!dirty || save.isPending} onclick={reset}>
                {m.undo()}
              </button>
              <button class="k-btn k-btn--primary" type="submit" disabled={!dirty || save.isPending}>
                {save.isPending ? m.saving() : m.save()}
              </button>
            </div>
          </form>
        {:else}
          <dl class="mt-facts">
            {@render fact("expiry", word(s.snapshot_expiry.enabled.value), s.snapshot_expiry.enabled.source)}
            {@render fact("keepDays", s.snapshot_expiry.keep_days.value, s.snapshot_expiry.keep_days.source)}
            {@render fact("keepLast", s.snapshot_expiry.keep_last.value, s.snapshot_expiry.keep_last.source)}
            {@render fact("orphans", word(s.orphans.enabled.value), s.orphans.enabled.source)}
            {@render fact("olderThan", s.orphans.older_than_days.value, s.orphans.older_than_days.source)}
          </dl>
        {/if}
      {:else if q.isError}
        <ErrorState read error={q.error} onRetry={() => q.refetch()} />
      {:else}
        <Loading lines={3} />
      {/if}
    </div>
  </section>
  <Confirm
    bind:open={asking}
    title={m.confirmTitle()}
    action={m.confirmAction()}
    danger
    busy={save.isPending}
    onconfirm={() => save.mutate()}
  >
    <p>{level === "table" ? m.confirmTable() : m.confirmWorkspace()}</p>
  </Confirm>
{/if}

<style>
  .mt-panel {
    max-width: 44rem;
    margin-top: var(--space-4);
  }
  .mt-panel p {
    margin: 0;
  }
  fieldset {
    min-width: 0;
    margin: 0;
    padding: 0;
    border: 0;
  }
  h3 {
    margin: 0;
    font-size: 14px;
  }
  .mt-facts {
    display: grid;
    gap: var(--space-3);
    margin: 0;
  }
  .mt-facts dt {
    color: var(--text-2);
    font-size: 13px;
  }
  .mt-facts dd {
    margin: 0;
  }
</style>
