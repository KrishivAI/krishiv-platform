<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What a setup check found: whether the source is ready, then what to fix, to look at and to know, and the SQL that
     adds the tables that the publication leaves out. -->
<script lang="ts">
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import CodePanel from "./CodePanel.svelte";
  import { verdict, type SourceCheck } from "./source-setup.ts";

  let { check }: { check: SourceCheck } = $props();

  const SHOWN = 20;
  const ICON = { refuse: "err", warn: "warn", note: "info" } as const;
  let all = $state(false);
  const shown = $derived(all ? check.findings : check.findings.slice(0, SHOWN));
</script>

<div class="found">
  <div class={["k-callout", check.passes ? "k-callout--ok" : "k-callout--err"]}>
    <Icon name={check.passes ? "check" : "err"} />
    <strong>{verdict(check)}</strong>
  </div>
  {#if shown.length}
    <ul aria-label={m.findings()}>
      {#each shown as f, i (i)}
        <li>
          <span class={["ic", f.severity]}><Icon name={ICON[f.severity]} small /></span>
          <div>
            <p>
              {#if f.severity !== "note"}<span class="sr-only">
                  {f.severity === "refuse" ? m.fix() : m.look()}
                </span>{/if}
              {f.message}
            </p>
            {#if f.fix}<p class="muted">{f.fix}</p>{/if}
          </div>
        </li>
      {/each}
    </ul>
    {#if shown.length < check.findings.length}
      <button class="k-btn k-btn--sm" type="button" onclick={() => (all = true)}>
        {m.showAll({ count: check.findings.length })}
      </button>
    {/if}
  {/if}
  {#if check.addTables}<CodePanel title={m.addTables()} code={check.addTables} />{/if}
</div>

<style>
  .found {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-3);
    justify-items: start;
    margin-top: var(--space-3);
  }
  .found > :global(:not(button)) {
    justify-self: stretch;
  }
  ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  li {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    gap: var(--space-2);
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--border);
  }
  li:last-child {
    border-bottom: 0;
  }
  p {
    margin: 0;
    overflow-wrap: anywhere;
  }
  .ic {
    color: var(--muted);
  }
  .ic.refuse {
    color: var(--err);
  }
  .ic.warn {
    color: var(--warn);
  }
</style>
