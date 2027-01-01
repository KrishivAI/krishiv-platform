<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One schedule of the job form: how often, at what time, in which zone, and what happens when the last run is
     still going. Cron text is one of the choices, and the only one for a schedule the others cannot say. The text
     is written only on a change, so opening a saved schedule never rewrites it. Render it keyed by its trigger. -->
<script lang="ts">
  import { untrack } from "svelte";
  import { atTime, expressionOf, pickOf, REPEATS, repeatAs, timeOf, type Pick } from "#lib/jobs/cron.ts";
  import { REPEAT_LABELS, weekdayName } from "#lib/jobs/schedule-text.ts";
  import { OVERLAPS, type Overlap, type TriggerValues } from "#lib/jobs/form.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import * as ep from "#lib/i18n/gen/jobs-edit-part.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let {
    ws,
    id,
    trigger,
    zones,
    problem,
    zoneProblem,
    overlaps = true,
    onchange,
  }: {
    ws: string;
    id: string;
    trigger: Readonly<TriggerValues>;
    zones: readonly string[];
    problem: string | undefined;
    zoneProblem: string | undefined;
    /** Whether it asks what to do while the last run is going. */
    overlaps?: boolean;
    onchange: (change: Partial<TriggerValues>) => void;
  } = $props();

  let pick = $state.raw(untrack(() => pickOf(trigger.expression)));
  function choose(next: Pick) {
    pick = next;
    onchange({ expression: expressionOf(next) });
  }

  const OVERLAP_LABELS: Record<Overlap, () => string> = {
    skip: em.formOverlapSkip,
    queue: em.formOverlapQueue,
    replace: em.formOverlapReplace,
  };
  const weekdays = $derived(Array.from({ length: 7 }, (_, d) => weekdayName(d, locale())));
  const minutes = Array.from({ length: 60 }, (_, n) => n);
  const days = Array.from({ length: 31 }, (_, n) => n + 1);

  // Loaded beside the form's own code: the form of a new job would weigh too much with it, and it waits for typing
  // to pause before it asks for anything.
  const preview = () => import("./FirePreview.svelte");
</script>

<div class="jb-grid">
  <div class="k-field" class:k-field--error={problem && pick.repeat !== "cron"}>
    <label for="{id}-repeat">{ep.formRepeat()}</label>
    <span class="k-select-wrap">
      <select
        id="{id}-repeat"
        class="k-select"
        bind:value={() => pick.repeat, (r) => choose(repeatAs(pick, r))}
        aria-invalid={problem && pick.repeat !== "cron" ? "true" : undefined}
        aria-describedby={problem && pick.repeat !== "cron" ? `${id}-cron-e` : undefined}
      >
        {#each REPEATS as r (r)}<option value={r}>{REPEAT_LABELS[r]()}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    {#if problem && pick.repeat !== "cron"}<p class="k-field-msg" id="{id}-cron-e">{problem}</p>{/if}
  </div>
  {#if pick.repeat === "cron"}
    <div class="k-field" class:k-field--error={problem}>
      <label for="{id}-cron">{ep.formCron()}</label>
      <input
        id="{id}-cron"
        class="k-input mono"
        bind:value={() => pick.expression, (expression) => choose({ ...pick, expression })}
        autocomplete="off"
        spellcheck="false"
        aria-invalid={problem ? "true" : undefined}
        aria-describedby={problem ? `${id}-cron-e ${id}-cron-h` : `${id}-cron-h`}
      />
      <p class="help" id="{id}-cron-h">{ep.formCronHelp()}</p>
      {#if problem}<p class="k-field-msg" id="{id}-cron-e">{problem}</p>{/if}
    </div>
  {:else}
    {#if pick.repeat === "weekly"}
      <div class="k-field">
        <label for="{id}-weekday">{ep.formWeekday()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-weekday"
            class="k-select"
            bind:value={() => pick.weekday, (weekday) => choose({ ...pick, weekday })}
          >
            {#each weekdays as name, d (d)}<option value={d}>{name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
    {:else if pick.repeat === "monthly"}
      <div class="k-field">
        <label for="{id}-day">{ep.formDay()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-day"
            class="k-select"
            bind:value={() => pick.day, (day) => choose({ ...pick, day })}
            aria-describedby={pick.day > 28 ? `${id}-day-h` : undefined}
          >
            {#each days as d (d)}<option value={d}>{d}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
        {#if pick.day > 28}<p class="help" id="{id}-day-h">{ep.formDayShort()}</p>{/if}
      </div>
    {/if}
    {#if pick.repeat === "hourly"}
      <div class="k-field">
        <label for="{id}-minute">{ep.formMinute()}</label>
        <span class="k-select-wrap">
          <select
            id="{id}-minute"
            class="k-select"
            bind:value={() => pick.minute, (minute) => choose({ ...pick, minute })}
          >
            {#each minutes as n (n)}<option value={n}>{n}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      </div>
    {:else}
      <div class="k-field">
        <label for="{id}-time">{ep.formTime()}</label>
        <!-- An emptied input shows the kept time again once it is left. -->
        <input
          id="{id}-time"
          class="k-input"
          type="time"
          value={timeOf(pick)}
          oninput={(e) => choose(atTime(pick, e.currentTarget.value))}
          onblur={(e) => (e.currentTarget.value = timeOf(pick))}
        />
      </div>
    {/if}
  {/if}
  <div class="k-field" class:k-field--error={zoneProblem}>
    <label for="{id}-tz">{ep.formZone()}</label>
    <span class="k-select-wrap">
      <select
        id="{id}-tz"
        class="k-select"
        bind:value={() => trigger.timeZone, (timeZone) => onchange({ timeZone })}
        aria-invalid={zoneProblem ? "true" : undefined}
        aria-describedby={zoneProblem ? `${id}-tz-e` : undefined}
      >
        {#each zones as z (z)}<option value={z}>{z}</option>{/each}
      </select>
      <Icon name="cd" small />
    </span>
    {#if zoneProblem}<p class="k-field-msg" id="{id}-tz-e">{zoneProblem}</p>{/if}
  </div>
  {#if overlaps}
    <div class="k-field">
      <label for="{id}-overlap">{em.formOverlap()}</label>
      <span class="k-select-wrap">
        <select
          id="{id}-overlap"
          class="k-select"
          bind:value={() => trigger.overlap, (overlap) => onchange({ overlap })}
        >
          {#each OVERLAPS as o (o)}<option value={o}>{OVERLAP_LABELS[o]()}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    </div>
  {/if}
</div>
<Lazy load={preview}>
  {#snippet children(FirePreview)}
    <FirePreview {ws} expression={trigger.expression} zone={trigger.timeZone} />
  {/snippet}
</Lazy>
