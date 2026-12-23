<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- System health, `/org/system` (served `GET /api/v1/org/system/health`): the parts of this install, each with its
     state, its figures and what to do. Read every 30 s while the page is visible. When the server says it cannot reach
     its database the page shows no part at all, only that and the command to run on the machine: old figures would
     look like an answer. After any other failure it keeps them and says they may be old. -->
<script lang="ts">
  import "#lib/health/health.css";
  import "#lib/health/system.css";
  import { createQuery } from "@tanstack/svelte-query";
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import { badgeClass } from "#lib/computes/model.ts";
  import { clock, overallText, stateView } from "#lib/health/model.ts";
  import { systemHealthQuery } from "#lib/health/queries.ts";
  import { fixPieces } from "#lib/health/fix.ts";
  import { figures, STATUS_COMMAND, systemPart, systemReason } from "#lib/health/system.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as h from "#lib/i18n/gen/health.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import * as m from "#lib/i18n/gen/system.ts";
  import { BACKUPS_SERVED } from "#lib/org/served.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const health = createQuery(() => systemHealthQuery());
  const unreachable = $derived(health.error instanceof ApiError && health.error.code === "unavailable");
  const data = $derived(unreachable ? undefined : health.data);
  const view = $derived(stateView(data?.state ?? ""));
  const facts = $derived(
    data
      ? [
          { name: m.versionPlatform(), value: data.version.platform },
          { name: m.versionRelease(), value: data.version.release },
          { name: m.versionSchema(), value: data.version.schema_release ?? m.versionNotRead() },
          { name: m.versionOldest(), value: data.version.oldest_release ?? m.versionNotRead() },
        ]
      : [],
  );
</script>

<svelte:head>
  <title>{m.title()} · {frame.areaOrganization()} · {frame.productName()}</title>
</svelte:head>

<div class="k-page">
  <div class="k-page-head">
    <div>
      <h1>{m.title()}</h1>
      <p class="sub">{m.intro()}</p>
    </div>
    {#if BACKUPS_SERVED}
      <a class="k-btn" href={resolve("/(app)/org/system/backups")}>{m.backups()}</a>
    {/if}
  </div>

  {#if data}
    <div class="hl-overall" role="status">
      <span class={badgeClass(view.tone)}>{view.word}</span>
      <p>{overallText(data)}</p>
    </div>
    <p class="hl-checked">{h.checkedAt({ time: clock(data.checked_at, locale(), timeZone()) })}</p>
    {#if health.error}
      <div class="hl-stale">
        <ErrorState read title={h.stale()} error={health.error} onRetry={() => void health.refetch()} />
      </div>
    {/if}
    {#if data.parts.length === 0}
      <p class="muted">{m.noParts()}</p>
    {:else}
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <div class="k-grid-wrap hl-system" tabindex="0" role="region" aria-label={m.tableLabel()}>
        <table class="k-grid k-grid--cards">
          <thead>
            <tr>
              <th scope="col">{m.colPart()}</th>
              <th scope="col">{m.colState()}</th>
              <th scope="col">{m.colFigures()}</th>
              <th scope="col">{m.colFix()}</th>
            </tr>
          </thead>
          <tbody>
            {#each data.parts as part (part.part)}
              {@const state = stateView(part.state)}
              {@const reason = systemReason(part)}
              {@const rows = figures(part, locale())}
              <tr>
                <td class="lead" data-label={m.colPart()}>{systemPart(part.part)}</td>
                <td data-label={m.colState()}>
                  <span class={badgeClass(state.tone)}>{state.word}</span>
                  {#if reason}<p>{reason}</p>{/if}
                </td>
                <td data-label={m.colFigures()}>
                  {#if rows.length > 0}
                    <dl class="hl-figures">
                      {#each rows as row (row.key)}<div>
                          <dt>{row.name}</dt>
                          <dd>{row.value}</dd>
                        </div>{/each}
                    </dl>
                  {:else}–{/if}
                </td>
                <td data-label={m.colFix()}>
                  {#if part.fix}
                    <!-- The server's own text, in English. -->
                    <span lang="en">
                      {#each fixPieces(part.fix) as piece, i (i)}{#if piece.code}<code>
                            {piece.text}
                          </code>{:else}{piece.text}{/if}{/each}
                    </span>
                  {:else}–{/if}
                </td>
              </tr>
            {/each}
          </tbody>
        </table>
      </div>
      <p class="hl-checked hl-facts">{m.processNote()}</p>
    {/if}
    <section class="k-panel hl-facts" aria-labelledby="system-version">
      <div class="k-panel-head"><h2 id="system-version">{m.versionTitle()}</h2></div>
      <div class="k-panel-body">
        <dl class="hl-stats">
          {#each facts as fact (fact.name)}<div>
              <dt>{fact.name}</dt>
              <dd>{fact.value}</dd>
            </div>{/each}
        </dl>
        <p class="muted">{m.versionNote()}</p>
      </div>
    </section>
  {:else if unreachable}
    <ErrorState read title={m.unreachableTitle()} error={health.error} onRetry={() => void health.refetch()} />
    <div class="hl-unreachable hl-facts">
      <p>{m.unreachableBody()}</p>
      <p><code>{STATUS_COMMAND}</code></p>
    </div>
  {:else if health.error}
    <ErrorState read error={health.error} onRetry={() => void health.refetch()} />
  {:else}
    <Loading stage={m.stage()} lines={4} />
  {/if}
</div>
