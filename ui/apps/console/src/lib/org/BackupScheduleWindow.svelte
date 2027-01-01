<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- When backups are made, how many are kept and where (a `PUT` with `If-Match`). What is typed keeps the version it was
     typed over, so a save after someone else's change is refused with `412` and says what they set. Made anew for each
     opening. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import * as w from "#lib/i18n/gen/backup-schedule.ts";
  import * as m from "#lib/i18n/gen/backups.ts";
  import * as own from "#lib/i18n/gen/backupspage.ts";
  import * as em from "#lib/i18n/gen/jobs-edit-part.ts";
  import { locale, timeZone } from "#lib/i18n/runtime.svelte.ts";
  import { atTime, expressionOf, pickOf, REPEATS, repeatAs, timeOf, type Pick } from "#lib/jobs/cron.ts";
  import { REPEAT_LABELS, weekdayName } from "#lib/jobs/schedule-text.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { zoneChoices } from "#lib/zones.ts";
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

  let {
    schedule,
    reread,
    onclose,
  }: {
    schedule: BackupSchedule;
    reread: () => Promise<BackupSchedule | undefined>;
    onclose: () => void;
  } = $props();

  const client = useQueryClient();
  const browserZones = Intl.supportedValuesOf("timeZone");
  const weekdays = Array.from({ length: 7 }, (_, d) => weekdayName(d, locale()));
  const minutes = Array.from({ length: 60 }, (_, n) => n);
  const days = Array.from({ length: 31 }, (_, n) => n + 1);

  // The schedule as it was when the window opened, or as it was read again after a refusal.
  // svelte-ignore state_referenced_locally
  let base = $state.raw(schedule);
  // svelte-ignore state_referenced_locally
  let d = $state(editOf(schedule));
  // svelte-ignore state_referenced_locally
  let pick = $state.raw(pickOf(schedule.cron));
  let open = $state(true);
  let problems = $state<Partial<Record<ScheduleField, string>>>({});
  let general = $state<{ text: string; hint?: string } | undefined>();
  /** From the click to the answer, dealt with: a field still disabled takes no focus. */
  let busy = $state(false);

  const zones = $derived(zoneChoices(browserZones, [base.timezone, d.timezone]));
  const target = $derived(base.targets.find((t) => t.name === d.target));
  const next = $derived.by(() => {
    if (!d.enabled) return w.off();
    if (!base.enabled || !base.next_at) return undefined;
    const time = whenText(base.next_at, locale(), timeZone());
    return Date.parse(base.next_at) < Date.now() ? w.nextLate({ time }) : w.nextAt({ time });
  });

  /** The cron text is written only on a change, so what the server gave is never rewritten. */
  function choose(to: Pick) {
    pick = to;
    d.cron = expressionOf(to);
    delete problems.cron;
  }

  const save = createMutation(() => ({
    mutationFn: async (keep: number) =>
      body(
        await api.PUT("/api/v1/org/system/backup-schedule", {
          params: { header: ifMatch(base.version) },
          body: { enabled: d.enabled, cron: d.cron.trim(), timezone: d.timezone, keep, target: d.target },
        }),
      ),
  }));

  /** Says why the save was refused. A `412` reads the schedule again: what is typed is then based on that read, or it is
   * done when they set the same. */
  async function refused(error: unknown, value: ScheduleEdit) {
    const reason = error instanceof Error ? error.message : String(error);
    if (!(error instanceof ApiError)) {
      general = { text: own.failed({ reason }) };
      return;
    }
    const field = refusedField(error);
    if (error.status === 412) {
      const fresh = await reread();
      if (!fresh) {
        general = { text: own.failed({ reason }) };
      } else if (sameEdit(editOf(fresh), value)) {
        open = false;
      } else {
        base = fresh;
        general = { text: own.stale({ theirs: summaryText(fresh) }) };
      }
    } else if (field) {
      problems = { [field]: reason };
    } else if (error.status === 403) {
      general = { text: m.refused() };
    } else {
      general = { text: own.failed({ reason }), ...(error.body?.hint && { hint: error.body.hint }) };
    }
  }

  async function submit() {
    if (busy) return;
    general = undefined;
    const value = $state.snapshot(d);
    const keep = parseKeep(value.keep);
    problems = {
      ...(value.cron.trim() === "" && { cron: w.cronMissing() }),
      ...(keep === undefined && { keep: w.keepInvalid() }),
    };
    if (keep === undefined || problems.cron) return;
    if (sameEdit(value, editOf(base))) {
      open = false;
      return;
    }
    busy = true;
    try {
      client.setQueryData(scheduleQuery().queryKey, await save.mutateAsync(keep));
      open = false;
    } catch (error) {
      await refused(error, value);
    } finally {
      busy = false;
    }
  }
</script>

{#snippet refusal()}
  {#if general}<BackupRefusal text={general.text} hint={general.hint} />{/if}
{/snippet}

<FormDialog
  bind:open
  look="window"
  title={w.scheduleTitle()}
  action={w.save()}
  {busy}
  locked={busy}
  notice={refusal}
  onsubmit={() => void submit()}
  {onclose}
>
  <div>
    <label class="k-check bk-on">
      <input type="checkbox" bind:checked={d.enabled} />
      {own.enabled()}
    </label>
    {#if next}<p class="help">{next}</p>{/if}
  </div>
  <Field label={w.repeat()} error={pick.repeat === "cron" ? undefined : problems.cron}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={() => pick.repeat, (r) => choose(repeatAs(pick, r))}>
          {#each REPEATS as r (r)}<option value={r}>{REPEAT_LABELS[r]()}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  {#if pick.repeat === "weekly"}
    <Field label={em.formWeekday()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={() => pick.weekday, (weekday) => choose({ ...pick, weekday })}>
            {#each weekdays as name, n (n)}<option value={n}>{name}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  {:else if pick.repeat === "monthly"}
    <Field label={em.formDay()} hint={pick.day > 28 ? em.formDayShort() : undefined}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={() => pick.day, (day) => choose({ ...pick, day })}>
            {#each days as n (n)}<option value={n}>{n}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  {/if}
  {#if pick.repeat === "cron"}
    <Field label={em.formCron()} help={em.formCronHelp()} error={problems.cron}>
      {#snippet control(at)}
        <input
          class="k-input mono"
          {...at}
          bind:value={() => pick.expression, (expression) => choose({ ...pick, expression })}
          maxlength="200"
          autocomplete="off"
          spellcheck="false"
        />
      {/snippet}
    </Field>
  {:else if pick.repeat === "hourly"}
    <Field label={em.formMinute()}>
      {#snippet control(at)}
        <span class="k-select-wrap">
          <select class="k-select" {...at} bind:value={() => pick.minute, (minute) => choose({ ...pick, minute })}>
            {#each minutes as n (n)}<option value={n}>{n}</option>{/each}
          </select>
          <Icon name="cd" small />
        </span>
      {/snippet}
    </Field>
  {:else}
    <Field label={em.formTime()}>
      {#snippet control(at)}
        <!-- An emptied input shows the kept time again once it is left. -->
        <input
          class="k-input"
          type="time"
          {...at}
          value={timeOf(pick)}
          oninput={(e) => choose(atTime(pick, e.currentTarget.value))}
          onblur={(e) => (e.currentTarget.value = timeOf(pick))}
        />
      {/snippet}
    </Field>
  {/if}
  <Field label={w.zone()} error={problems.timezone}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={d.timezone}>
          {#each zones as zone (zone)}<option value={zone}>{zone}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  <Field label={own.keep()} help={w.keepHelp()} error={problems.keep}>
    {#snippet control(at)}
      <input class="k-input" {...at} bind:value={d.keep} inputmode="numeric" autocomplete="off" />
    {/snippet}
  </Field>
  <Field
    label={own.target()}
    help={w.targetHelp()}
    hint={target?.same_machine ? w.sameMachine() : undefined}
    error={problems.target}
  >
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={d.target}>
          {#if !target}<option value={d.target}>{w.targetGone({ name: targetText(d.target) })}</option>{/if}
          {#each base.targets as t (t.name)}<option value={t.name}>{targetText(t.name)}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
</FormDialog>
