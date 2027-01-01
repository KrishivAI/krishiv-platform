<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One part of a health answer: its state, why, its counts, and where to look next. A part that could not be read
     says so and shows no number. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { badgeClass } from "#lib/computes/model.ts";
  import { durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/health.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { DEFAULT_FILTERS, filterSearch } from "#lib/queries/model.ts";
  import { countRows, partName, quiet, reasonText, windowText, type Part } from "./model.ts";
  import { stateView } from "./state.ts";

  // `everyone`: the reader may see other people's queries. Without it the Queries page shows only their own.
  let { part, ws, everyone }: { part: Part; ws: string; everyone: boolean } = $props();

  const failed = $derived(
    filterSearch({ ...DEFAULT_FILTERS, ...(everyone ? { person: "everyone" as const } : {}), status: "failed" }),
  );

  const view = $derived(stateView(part.state));
  const rows = $derived(countRows(part));
  const reason = $derived(reasonText(part));
  const span = $derived(windowText(part.window));
  const readable = $derived(part.state !== "unavailable");
  const wait = $derived(readable ? part.queue_wait_p95_ms : undefined);
  const failures = $derived(readable ? (part.top_failures ?? []) : []);
  const number = $derived(new Intl.NumberFormat(locale()));
  const id = $derived(`part-${part.part}`);
</script>

<section class="k-panel hl-part" aria-labelledby={id}>
  <div class="k-panel-head">
    <h2 {id}>{partName(part.part)}</h2>
    <span class={badgeClass(view.tone)}>{view.word}</span>
    {#if span}<span class="hl-window">{span}</span>{/if}
  </div>
  <div class="k-panel-body">
    {#if reason}<p>{reason}</p>{/if}
    {#if quiet(part)}<p class="muted">{m.noQueries()}</p>{/if}
    {#if rows.length > 0 || wait != null}
      <dl class="hl-stats">
        {#each rows as r (r.key)}
          <div>
            <dt>{r.name}</dt>
            <dd>{number.format(r.count)}</dd>
          </div>
        {/each}
        {#if wait != null}
          <div>
            <dt>{m.queueWait()}</dt>
            <dd>{durationText(wait, locale())}</dd>
          </div>
        {/if}
      </dl>
    {/if}
    {#if failures.length > 0}
      <div>
        <h3>{m.topFailures()}</h3>
        <ul class="hl-errors">
          {#each failures as f (f.error_class)}
            <li><code>{f.error_class}</code><span>{m.failureTimes({ count: f.count })}</span></li>
          {/each}
        </ul>
      </div>
    {/if}
    {#if part.part === "computes"}
      <a class="k-btn" href={resolve("/(app)/w/[ws]/computes", { ws })}>{m.openComputes()}</a>
    {:else if part.part === "queries"}
      <!-- The counts are everyone's; without Monitor the link leads to the reader's own list, and says so. -->
      <!-- eslint-disable-next-line svelte/no-navigation-without-resolve -- resolve() with the query string behind it -->
      <a class="k-btn" href={resolve("/(app)/w/[ws]/queries", { ws }) + failed}>
        {everyone ? m.openFailed() : m.openMyFailed()}
      </a>
    {/if}
  </div>
</section>
