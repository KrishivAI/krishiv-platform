<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The backups made, newest first: state and why it failed, size, how long it took, and when a restore was last tried
     with it. -->
<script lang="ts">
  import { badgeClass } from "#lib/computes/model.ts";
  import { dataBytes, durationText } from "#lib/format.ts";
  import * as m from "#lib/i18n/gen/backups.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import {
    failureText,
    stateText,
    stateTone,
    targetText,
    tookMs,
    triggerText,
    whenText,
    type Backup,
  } from "./backups.ts";

  let { backups }: { backups: Backup[] } = $props();
  const when = (iso: string) => whenText(iso, locale(), timeZone());
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div class="k-grid-wrap bk-list" tabindex="0" role="region" aria-label={m.listLabel()}>
  <table class="k-grid k-grid--cards">
    <thead>
      <tr>
        <th scope="col">{m.colRequested()}</th>
        <th scope="col">{m.colState()}</th>
        <th scope="col">{m.colTrigger()}</th>
        <th scope="col">{m.colTarget()}</th>
        <th scope="col">{m.colSize()}</th>
        <th scope="col">{m.colDuration()}</th>
        <th scope="col">{m.colTried()}</th>
      </tr>
    </thead>
    <tbody>
      {#each backups as b (b.id)}
        {@const failure = failureText(b)}
        {@const took = tookMs(b)}
        <tr>
          <td class="lead" data-label={m.colRequested()}>
            <p>{when(b.requested_at)}</p>
            <code>{b.id}</code>
          </td>
          <td data-label={m.colState()}>
            <span class={badgeClass(stateTone(b.state))}>{stateText(b.state)}</span>
            {#if failure}<p>{failure}</p>{/if}
          </td>
          <td data-label={m.colTrigger()}>{triggerText(b.trigger)}</td>
          <td data-label={m.colTarget()}>{targetText(b.target)}</td>
          <td class="bk-one-line" data-label={m.colSize()}>
            {b.size_bytes == null ? m.none() : dataBytes(b.size_bytes, locale())}
          </td>
          <td class="bk-one-line" data-label={m.colDuration()}>
            {took === undefined ? m.none() : durationText(took, locale())}
          </td>
          <td data-label={m.colTried()}>
            {b.verified_at ? when(b.verified_at) : b.state === "complete" ? m.never() : m.none()}
          </td>
        </tr>
      {/each}
    </tbody>
  </table>
</div>
