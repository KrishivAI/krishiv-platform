<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What starts the pipeline by itself: a form for who may change the pipeline here, else a list to read. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/pipelines-flow.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import { startedText } from "#lib/queries/live.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { zoneName } from "#lib/zones.ts";
  import { triggersQuery } from "./queries.ts";
  import ScheduleForm from "./ScheduleForm.svelte";
  import { draftOf, lagText, type TriggerState } from "./triggers.ts";

  let {
    ws,
    pipeline,
    editable,
    deployed,
    managed,
  }: { ws: string; pipeline: string; editable: boolean; deployed: boolean; managed: boolean } = $props();

  const triggers = createQuery(() => triggersQuery(ws, pipeline));
  const now = Date.now();

  function triggerText({ trigger }: TriggerState): string {
    const draft = draftOf(trigger);
    if (draft.kind === "cron")
      return `${repeatText(draft.values.expression, locale())}, ${zoneName(draft.values.timeZone)}`;
    if ("seconds" in trigger) return m.lagSummary({ lag: lagText(trigger.seconds, locale()) });
    return m.otherTrigger({ kind: trigger.kind });
  }
</script>

<!-- `next` is off for a cron form: its preview already names the next runs. -->
{#snippet status(t: TriggerState, next = true)}
  {#if next && t.next_run_at}<p class="help">{m.nextAt({ time: startedText(t.next_run_at, now, locale()) })}</p>{/if}
  {#if t.attainable === false}<p class="k-callout k-callout--warn">{m.lagTooShort()}</p>{/if}
  {#if t.last_error}<p class="k-callout k-callout--warn">{m.lastError({ error: t.last_error })}</p>{/if}
{/snippet}

{#if triggers.isPending}
  <Loading />
{:else if triggers.isError && !triggers.data}
  <ErrorState error={triggers.error} onRetry={() => void triggers.refetch()} />
{:else if triggers.data}
  <div class="stack ps">
    <p class="help">{managed ? m.scheduleManaged() : m.scheduleIntro()}</p>
    {#if !deployed}<p class="k-callout">{m.scheduleNotDeployed()}</p>{/if}
    {#if editable}
      <ScheduleForm {ws} {pipeline} triggers={triggers.data.triggers} {status} />
    {:else if triggers.data.triggers.length === 0}
      <p>{m.scheduleNone()}</p>
    {:else}
      <ul class="ps-list stack">
        {#each triggers.data.triggers as t, i (i)}
          <li>
            {triggerText(t)}
            {@render status(t)}
          </li>
        {/each}
      </ul>
    {/if}
  </div>
{/if}

<style>
  .ps {
    max-width: 720px;
  }
  .ps-list {
    margin: 0;
    padding: 0;
    list-style: none;
  }
</style>
