<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity, Health, `/w/{ws}/monitoring` (served `GET …/health`): whether the workspace is healthy, one panel per part the
     server reports. Read every 30 s while the page is visible. A check that fails later keeps the last figures and
     says they may be old. Under them, the last weeks' failures by cause, with a read of their own. -->
<script lang="ts">
  import "#lib/health/health.css";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery } from "@tanstack/svelte-query";
  import { badgeClass } from "#lib/computes/model.ts";
  import Coverage from "#lib/health/Coverage.svelte";
  import PartPanel from "#lib/health/Part.svelte";
  import { clock } from "#lib/health/model.ts";
  import { stateView } from "#lib/health/state.ts";
  import { stale } from "#lib/i18n/gen/health-states.ts";
  import { overallText } from "#lib/health/overall.ts";
  import { healthQuery } from "#lib/health/queries.ts";
  import { menuLabel } from "#lib/frame/labels.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as m from "#lib/i18n/gen/health.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const health = createQuery(() => healthQuery(ws));
  const caps = createQuery(() => capabilitiesQuery(ws));
  const everyone = $derived((caps.data?.monitor?.length ?? 0) > 0);
  const data = $derived(health.data);
  const view = $derived(stateView(data?.state ?? ""));
</script>

<svelte:head><title>{m.title()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>

<div class="k-page">
  <PageHead
    title={m.title()}
    lead={m.intro()}
    help={m.rules()}
    back={{ href: resolve("/(app)/w/[ws]/activity", { ws }), label: menuLabel("activity") }}
  />
  {#if data}
    <p class="hl-line">
      <span class={badgeClass(view.tone)}>{view.word}</span>
      <!-- Only the state is announced: the time changes with every check. -->
      <span class="hl-overall" role="status">{overallText(data)}</span>
      <span class="hl-checked">{m.checkedAt({ time: clock(data.checked_at, locale(), timeZone()) })}</span>
    </p>
  {/if}

  {#if data}
    {#if health.error}
      <div class="hl-stale">
        <ErrorState read title={stale()} error={health.error} onRetry={() => void health.refetch()} />
      </div>
    {/if}
    {#if data.parts.length === 0}
      <p class="muted">{m.noParts()}</p>
    {:else}
      <div class="hl-parts">
        {#each data.parts as part (part.part)}<PartPanel {part} {ws} {everyone} />{/each}
      </div>
    {/if}
  {:else if health.error}
    <ErrorState read error={health.error} onRetry={() => void health.refetch()} />
  {:else}
    <Loading stage={m.stage()} lines={4} />
  {/if}
  {#if data || health.error}<Coverage {ws} />{/if}
</div>
