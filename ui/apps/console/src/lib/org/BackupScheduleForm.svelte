<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When backups are made, how many are kept and where (a `PUT` with `If-Match`). What is typed keeps the version it was
     typed over, so a save after someone else's change is refused with `412` and says what they set. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/backups.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { zoneChoices } from "#lib/zones.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import BackupRefusal from "./BackupRefusal.svelte";
  import {
    editOf,
    parseKeep,
    refusedField,
    sameEdit,
    scheduleQuery,
    summaryText,
    targetText,
    whenText,
    type BackupSchedule,
    type ScheduleEdit,
    type ScheduleField,
  } from "./backups.ts";

  let { schedule, reread }: { schedule: BackupSchedule; reread: () => Promise<BackupSchedule | undefined> } = $props();

  const client = useQueryClient();
  const id = $props.id();
  const browserZones = Intl.supportedValuesOf("timeZone");

  let edit = $state<{ value: ScheduleEdit; version: number } | undefined>();
  let problems = $state<Partial<Record<ScheduleField, string>>>({});
  let general = $state<{ text: string; hint?: string } | undefined>();
  let done = $state(false);
  /** From the click to the answer, dealt with: a field still disabled takes no focus. */
  let busy = $state(false);
  let form = $state<HTMLFormElement>();
  let saved = $state<HTMLElement>();

  const shown = $derived(edit?.value ?? editOf(schedule));
  const changed = $derived(edit !== undefined && !sameEdit(edit.value, editOf(schedule)));
  const zones = $derived(zoneChoices(browserZones, [schedule.timezone, shown.timezone]));
  const target = $derived(schedule.targets.find((t) => t.name === shown.target));
  const late = $derived(schedule.next_at ? Date.parse(schedule.next_at) < Date.now() : false);

  function set(change: Partial<ScheduleEdit>) {
    edit = { value: { ...shown, ...change }, version: edit?.version ?? schedule.version };
    for (const field of Object.keys(change)) delete problems[field as ScheduleField];
    done = false;
  }
  function discard() {
    edit = undefined;
    problems = {};
    general = undefined;
    done = false;
  }

  const save = createMutation(() => ({
    mutationFn: async ({ value, keep, version }: { value: ScheduleEdit; keep: number; version: number }) =>
      body(
        await api.PUT("/api/v1/org/system/backup-schedule", {
          params: { header: ifMatch(version) },
          body: {
            enabled: value.enabled,
            cron: value.cron.trim(),
            timezone: value.timezone,
            keep,
            target: value.target,
          },
        }),
      ),
  }));

  /** Says why the save was refused. A `412` reads the schedule again: what is typed is then based on that read, or gone
   * when they set the same. */
  async function refused(error: unknown, value: ScheduleEdit) {
    const reason = error instanceof Error ? error.message : String(error);
    if (!(error instanceof ApiError)) {
      general = { text: m.failed({ reason }) };
      return;
    }
    const field = refusedField(error);
    if (error.status === 412) {
      const fresh = await reread();
      if (!fresh) {
        general = { text: m.failed({ reason }) };
      } else if (sameEdit(editOf(fresh), value)) {
        edit = undefined;
      } else {
        edit = { value, version: fresh.version };
        general = { text: m.stale({ theirs: summaryText(fresh) }) };
      }
    } else if (field) {
      problems = { [field]: reason };
    } else if (error.status === 403) {
      general = { text: m.refused() };
    } else {
      general = { text: m.failed({ reason }), hint: error.body?.hint };
    }
  }

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (!edit || !changed || busy) return;
    general = undefined;
    done = false;
    const { value, version } = $state.snapshot(edit);
    const keep = parseKeep(value.keep);
    problems = {
      ...(value.cron.trim() === "" && { cron: m.cronMissing() }),
      ...(keep === undefined && { keep: m.keepInvalid() }),
    };
    if (keep !== undefined && !problems.cron) {
      busy = true;
      try {
        client.setQueryData(scheduleQuery().queryKey, await save.mutateAsync({ value, keep, version }));
        edit = undefined;
      } catch (error) {
        await refused(error, value);
      } finally {
        busy = false;
      }
    }
    await tick(); // the fields are enabled again, or what was saved is shown
    if (Object.keys(problems).length > 0) {
      form?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
    } else if (general) {
      form?.querySelector<HTMLElement>("button.k-btn--primary")?.focus();
    } else {
      done = true;
      await tick(); // the Save button is disabled now: focus goes to what it did
      saved?.focus();
    }
  }

  const described = (field: ScheduleField, help: boolean) =>
    [problems[field] && `${id}-${field}-e`, help && `${id}-${field}-h`].filter(Boolean).join(" ") || undefined;
</script>

{#snippet problem(field: ScheduleField)}
  {#if problems[field]}<p class="k-field-msg" id="{id}-{field}-e">{problems[field]}</p>{/if}
{/snippet}

<form class="stack s-form" aria-label={m.scheduleForm()} novalidate onsubmit={submit} bind:this={form}>
  {#if general}<BackupRefusal text={general.text} hint={general.hint} />{/if}
  <fieldset class="stack" disabled={busy}>
    <section class="k-panel" aria-labelledby="{id}-s">
      <div class="k-panel-head"><h2 id="{id}-s">{m.schedule()}</h2></div>
      <div class="k-panel-body stack">
        <div>
          <label class="k-check bk-on">
            <input
              type="checkbox"
              checked={shown.enabled}
              onchange={(e) => set({ enabled: e.currentTarget.checked })}
            />
            {m.enabled()}
          </label>
          {#if !schedule.enabled}
            <p class="help">{m.off()}</p>
          {:else if schedule.next_at}
            {@const time = whenText(schedule.next_at, locale(), timeZone())}
            <p class="help">{late ? m.nextLate({ time }) : m.nextAt({ time })}</p>
          {/if}
        </div>
        <div class="k-field" class:k-field--error={problems.cron}>
          <label for="{id}-cron">{m.cron()}</label>
          <input
            id="{id}-cron"
            class="k-input mono"
            value={shown.cron}
            oninput={(e) => set({ cron: e.currentTarget.value })}
            maxlength="200"
            autocomplete="off"
            spellcheck="false"
            aria-invalid={problems.cron ? "true" : undefined}
            aria-describedby={described("cron", true)}
          />
          <p class="help" id="{id}-cron-h">{m.cronHelp()}</p>
          {@render problem("cron")}
        </div>
        <div class="k-field" class:k-field--error={problems.timezone}>
          <label for="{id}-timezone">{m.zone()}</label>
          <select
            id="{id}-timezone"
            class="k-select"
            value={shown.timezone}
            onchange={(e) => set({ timezone: e.currentTarget.value })}
            aria-invalid={problems.timezone ? "true" : undefined}
            aria-describedby={described("timezone", false)}
          >
            {#each zones as zone (zone)}<option value={zone}>{zone}</option>{/each}
          </select>
          {@render problem("timezone")}
        </div>
        <div class="k-field" class:k-field--error={problems.keep}>
          <label for="{id}-keep">{m.keep()}</label>
          <input
            id="{id}-keep"
            class="k-input"
            value={shown.keep}
            oninput={(e) => set({ keep: e.currentTarget.value })}
            inputmode="numeric"
            autocomplete="off"
            aria-invalid={problems.keep ? "true" : undefined}
            aria-describedby={described("keep", true)}
          />
          <p class="help" id="{id}-keep-h">{m.keepHelp()}</p>
          {@render problem("keep")}
        </div>
        <div class="k-field" class:k-field--error={problems.target}>
          <label for="{id}-target">{m.target()}</label>
          <select
            id="{id}-target"
            class="k-select"
            value={shown.target}
            onchange={(e) => set({ target: e.currentTarget.value })}
            aria-invalid={problems.target ? "true" : undefined}
            aria-describedby={described("target", true)}
          >
            {#if !target}<option value={shown.target}>{m.targetGone({ name: targetText(shown.target) })}</option>{/if}
            {#each schedule.targets as t (t.name)}<option value={t.name}>{targetText(t.name)}</option>{/each}
          </select>
          <p class="help" id="{id}-target-h">
            {#if target?.same_machine}{m.sameMachine()}{/if}
            {m.targetHelp()}
          </p>
          {@render problem("target")}
        </div>
      </div>
    </section>
  </fieldset>
  {#if done}
    <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
      <Icon name="check" />{m.saved()}
    </div>
  {/if}
  <div class="row">
    {#if changed}<span class="muted">{m.unsaved()}</span>{/if}
    <span class="spacer"></span>
    <button type="button" class="k-btn" disabled={!changed || busy} onclick={discard}>{m.discard()}</button>
    <button class="k-btn k-btn--primary" disabled={!changed || busy}>{busy ? m.saving() : m.save()}</button>
  </div>
</form>
