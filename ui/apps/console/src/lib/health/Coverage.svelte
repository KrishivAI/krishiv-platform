<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Failures by cause: by week, how many failed queries the diagnosis rules explained, and the error classes of those
     they could not. It has its own read, so a failure here leaves the health figures above as they are. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/health.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { causeName, cutAfterDays, explainedPercent, noFailures, weekCauses, weekText } from "./coverage.ts";
  import { failureCausesQuery } from "./queries.ts";

  let { ws }: { ws: string } = $props();

  const read = createQuery(() => failureCausesQuery(ws));
  const data = $derived(read.data);
  const cut = $derived(data && cutAfterDays(data));
  const number = $derived(new Intl.NumberFormat(locale()));
  const percent = $derived(new Intl.NumberFormat(locale(), { style: "percent" }));
</script>

<section class="k-panel hl-part hl-causes" aria-labelledby="failure-causes">
  <div class="k-panel-head">
    <h2 id="failure-causes">{m.causesTitle()}</h2>
    <span class="hl-window">{m.causesWindow()}</span>
  </div>
  <div class="k-panel-body">
    {#if read.error}
      <ErrorState
        read
        title={data ? m.causesStale() : undefined}
        error={read.error}
        onRetry={() => void read.refetch()}
      />
    {/if}
    {#if data}
      {#if noFailures(data)}
        <p class="muted">{m.causesNone()}</p>
      {:else}
        <p>{m.causesIntro()}</p>
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <div class="k-grid-wrap" tabindex="0" role="region" aria-label={m.causesTable()}>
          <table class="k-grid k-grid--cards">
            <thead>
              <tr>
                <th scope="col">{m.colWeek()}</th>
                <th scope="col" class="num">{m.colFailures()}</th>
                <th scope="col" class="num">{m.colExplained()}</th>
                <th scope="col" class="num">{m.colUnexplained()}</th>
                <th scope="col" class="num">{m.colUndiagnosed()}</th>
                <th scope="col" class="num">{m.colShare()}</th>
                <th scope="col">{m.colCauses()}</th>
              </tr>
            </thead>
            <tbody>
              {#each data.weeks as w (w.starts_at)}
                {@const share = explainedPercent(w)}
                {@const causes = weekCauses(w)}
                <tr>
                  <td class="lead" data-label={m.colWeek()}>
                    <span class="hl-week">{weekText(w, locale())}</span>
                    {#if w.current}<span class="hl-note">{m.weekCurrent()}</span>{/if}
                    {#if w.partly_kept}<span class="hl-note">{m.weekPartlyKept()}</span>{/if}
                  </td>
                  <td class="num" data-label={m.colFailures()}>{number.format(w.failures)}</td>
                  <td class="num" data-label={m.colExplained()}>{number.format(w.explained)}</td>
                  <td class="num" data-label={m.colUnexplained()}>{number.format(w.unexplained)}</td>
                  <td class="num" data-label={m.colUndiagnosed()}>{number.format(w.undiagnosed)}</td>
                  <td class="num" data-label={m.colShare()}>
                    {share === undefined ? m.shareNone() : percent.format(share / 100)}
                  </td>
                  <td data-label={m.colCauses()}>
                    {#if causes.shown.length === 0}
                      {m.shareNone()}
                    {:else}
                      <span class="hl-cause-list">
                        {#each causes.shown as c (c.cause)}
                          <span>{m.causeCount({ cause: causeName(c.cause), n: number.format(c.count) })}</span>
                        {/each}
                        {#if causes.others > 0}
                          <span>{m.causeCount({ cause: m.causeOthers(), n: number.format(causes.others) })}</span>
                        {/if}
                      </span>
                    {/if}
                  </td>
                </tr>
              {/each}
            </tbody>
          </table>
        </div>
        {#if data.unexplained_classes.length > 0}
          <div>
            <h3>{m.unexplainedTitle()}</h3>
            <p class="muted">{m.unexplainedIntro()}</p>
            <ul class="hl-errors">
              {#each data.unexplained_classes as f (f.error_class)}
                <li><code>{f.error_class}</code><span>{m.failureTimes({ count: f.count })}</span></li>
              {/each}
            </ul>
          </div>
        {/if}
      {/if}
      {#if cut !== undefined}<p class="muted">{m.causesKept({ count: cut })}</p>{/if}
    {:else if !read.error}
      <Loading stage={m.causesStage()} lines={3} />
    {/if}
  </div>
</section>
