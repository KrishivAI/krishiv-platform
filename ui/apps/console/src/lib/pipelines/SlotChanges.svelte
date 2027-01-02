<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The replication slots a deploy makes and drops on the source databases, each with a tick of its own: they hold back
     the log of a server that Krishiv does not run. -->
<script lang="ts">
  import { dataBytes } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/pipelines-slots.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { slotKey, type PlannedSlot } from "./slots.ts";

  let {
    slots,
    ticked = $bindable(),
    disabled,
  }: { slots: PlannedSlot[]; ticked: Record<string, boolean>; disabled: boolean } = $props();

  const uid = $props.id();
  const SHOWN = 5;

  function tablesText({ tables }: PlannedSlot): string {
    const named = tables.slice(0, SHOWN).join(", ");
    const more = tables.length - SHOWN;
    return more > 0 ? m.tablesMore({ tables: named, count: more }) : m.tables({ tables: named });
  }
  function lines(s: PlannedSlot): string[] {
    const { publication } = s;
    const managed = s.publication_mode === "managed";
    if (s.action === "drop") return [...(managed ? [m.managedDrop({ publication })] : []), m.dropLoses()];
    return [
      ...(s.tables.length > 0 ? [tablesText(s)] : []),
      managed ? m.managed({ publication }) : m.provided({ publication }),
      s.wal_limit_bytes == null ? m.noLimit() : m.limit({ bytes: dataBytes(s.wal_limit_bytes, locale()) }),
    ];
  }
</script>

<h3 id="{uid}-h">{m.title()}</h3>
<ul aria-labelledby="{uid}-h">
  {#each slots as s, i (slotKey(s))}
    {@const key = slotKey(s)}
    <li>
      <div class="what" id="{uid}-{i}">
        <strong>{s.action === "drop" ? m.drop({ slot: s.slot_name }) : m.create({ slot: s.slot_name })}</strong>
        <p>{m.inDatabase({ database: s.database, server: s.server })}</p>
        {#each lines(s) as line (line)}<p>{line}</p>{/each}
      </div>
      <label>
        <input
          type="checkbox"
          {disabled}
          aria-describedby="{uid}-{i}"
          checked={ticked[key] === true}
          onchange={(e) => (ticked = { ...ticked, [key]: e.currentTarget.checked })}
        />
        {s.action === "drop" ? m.allowDrop() : m.allowCreate()}
      </label>
    </li>
  {/each}
</ul>

<style>
  h3 {
    font: var(--t-section);
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: var(--space-3) var(--space-6);
    padding: var(--space-3) 0;
    border-top: 1px solid var(--border);
  }
  .what {
    overflow-wrap: anywhere;
  }
  .what p {
    margin-top: var(--space-1);
  }
  label {
    display: flex;
    gap: var(--space-2);
    align-items: baseline;
    align-self: start;
  }
  @media (max-width: 767px) {
    li {
      grid-template-columns: minmax(0, 1fr);
    }
    label {
      align-items: center;
      min-height: 44px;
    }
  }
</style>
