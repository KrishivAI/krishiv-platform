<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Product analytics on the organization's settings page: record events or not, and how long they are kept. Each
     changed setting is its own `PUT` with `If-Match`; a `412` says what the other admin set and keeps what was chosen.
     "Delete all events" is not shown: it has no route yet. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { tick } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { getLive } from "#lib/api/live.svelte.ts";
  import * as m from "#lib/i18n/gen/orgsettings.ts";
  import {
    ANALYTICS_FIELDS,
    ANALYTICS_KEYS,
    type AnalyticsField,
    analyticsQuery,
    type AnalyticsSettings,
    analyticsWord,
    DAYS,
    parseAnalytics,
    sameAnalytics,
  } from "#lib/org/analytics.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  const settings = createQuery(() => analyticsQuery());
  $effect(() => getLive()?.watch(["setting.update"]));
  const client = useQueryClient();
  const id = $props.id();

  // What is typed, per field, with the version it is based on.
  let edits = $state<Partial<Record<AnalyticsField, { text: string; version: number }>>>({});
  let problems = $state<Partial<Record<AnalyticsField, string>>>({});
  let general = $state("");
  let done = $state("");
  let saved = $state<HTMLElement>();

  const base = (f: AnalyticsField): string => String(settings.data?.[f].value ?? "");
  const version = (f: AnalyticsField): number => settings.data?.[f].version ?? 0;
  const shown = (f: AnalyticsField): string => edits[f]?.text ?? base(f);
  const changed = $derived(ANALYTICS_FIELDS.filter((f) => edits[f] !== undefined && edits[f]?.text !== base(f)));

  function type(f: AnalyticsField, text: string) {
    edits[f] = { text, version: edits[f]?.version ?? version(f) };
    delete problems[f];
    done = "";
  }
  function discard() {
    edits = {};
    problems = {};
    general = "";
    done = "";
  }

  /** What a refusal leaves at the field; true when there is nothing left to say or save. */
  async function refused(f: AnalyticsField, error: unknown): Promise<boolean> {
    if (error instanceof ApiError && error.status === 412) {
      const fresh = await settings.refetch();
      const edit = edits[f];
      if (fresh.isError || !fresh.data || !edit) {
        general = m.failed({ reason: error.message });
      } else if (sameAnalytics(f, edit.text, fresh.data[f].value)) {
        delete edits[f]; // they set what was chosen here
        return true;
      } else {
        edit.version = version(f);
        problems[f] = m.stale({ value: analyticsWord(f, base(f)) });
      }
    } else if (error instanceof ApiError && error.status === 400) {
      problems[f] = error.message;
    } else {
      general = m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
    return false;
  }

  // Each change is its own call: what saved stays saved, what was refused keeps its text.
  const save = createMutation(() => ({
    mutationFn: async (fields: readonly AnalyticsField[]) => {
      let failures = 0;
      for (const f of fields) {
        const edit = edits[f];
        const parsed = edit && parseAnalytics(f, edit.text);
        if (!edit || !parsed?.ok) continue;
        try {
          const set = body(
            await api.PUT("/api/v1/org/settings/{key}", {
              params: { path: { key: ANALYTICS_KEYS[f] }, header: ifMatch(edit.version) },
              body: { value: parsed.value },
            }),
          );
          // A read begun before this save would bring the old value back.
          await client.cancelQueries({ queryKey: analyticsQuery().queryKey });
          client.setQueryData(analyticsQuery().queryKey, (old: AnalyticsSettings | undefined) =>
            old ? { ...old, [f]: set } : old,
          );
          delete edits[f];
        } catch (error) {
          if (error instanceof ApiError && error.status === 401) throw error; // the sign-in page takes over
          if (!(await refused(f, error))) failures++;
        }
      }
      return failures;
    },
  }));

  // The first field with a message takes focus once the fields are enabled again, a task after the save's answer.
  let refusedIn = $state<HTMLFormElement>();
  $effect(() => {
    const form = refusedIn;
    if (!form || save.isPending) return;
    refusedIn = undefined;
    void tick().then(() =>
      form
        .querySelector<HTMLElement>("input[aria-invalid=true], [role=radiogroup][aria-invalid=true] input:checked")
        ?.focus(),
    );
  });

  async function submit(e: SubmitEvent) {
    e.preventDefault();
    if (save.isPending) return;
    const form = e.currentTarget as HTMLFormElement;
    general = "";
    done = "";
    problems = {};
    for (const f of changed) {
      const parsed = parseAnalytics(f, shown(f));
      if (!parsed.ok) problems[f] = parsed.problem;
    }
    if (Object.keys(problems).length === 0) {
      const failures = await save.mutateAsync(changed).catch(() => undefined);
      if (failures === undefined) return;
      if (failures === 0) {
        done = m.saved();
        await tick(); // the Save button is disabled now: focus goes to what it did
        saved?.focus();
        return;
      }
    }
    refusedIn = form;
  }
</script>

{#snippet choice(value: "off" | "on", label: string, help: string)}
  <div class="choice">
    <label class="k-check">
      <input
        type="radio"
        name="{id}-events"
        {value}
        checked={shown("events") === value}
        onchange={() => type("events", value)}
        aria-describedby="{id}-{value}-h"
      />
      {label}
    </label>
    <p class="muted" id="{id}-{value}-h">{help}</p>
  </div>
{/snippet}

{#if settings.isPending}
  <Loading lines={4} stage={m.analyticsLoading()} />
{:else if settings.isError && !settings.data}
  <ErrorState read error={settings.error} onRetry={() => settings.refetch()} />
{:else if settings.data}
  <form class="stack" aria-label={m.analyticsFormLabel()} novalidate onsubmit={submit}>
    {#if general}<div class="k-callout k-callout--err" role="alert"><Icon name="warn" />{general}</div>{/if}
    <fieldset class="stack" disabled={save.isPending}>
      <section class="k-panel" aria-labelledby="{id}-a">
        <div class="k-panel-head"><h2 id="{id}-a">{m.analytics()}</h2></div>
        <div class="k-panel-body stack">
          <p>{m.analyticsIntro()}</p>
          <p>{m.analyticsAlso()}</p>
          <p>{m.analyticsRule()}</p>
          <div
            class="stack"
            role="radiogroup"
            aria-labelledby="{id}-events"
            aria-invalid={problems.events ? "true" : undefined}
            aria-describedby={problems.events ? `${id}-events-e` : undefined}
          >
            <p class="k-label" id="{id}-events">{m.analyticsEvents()}</p>
            {@render choice("off", m.analyticsOff(), m.analyticsOffHelp())}
            {@render choice("on", m.analyticsOn(), m.analyticsOnHelp())}
            {#if problems.events}<p class="k-field-msg" id="{id}-events-e">{problems.events}</p>{/if}
          </div>
          <div class="k-field" class:k-field--error={problems.days}>
            <label for="{id}-days">{m.analyticsDays()}</label>
            <input
              id="{id}-days"
              class="k-input"
              inputmode="numeric"
              autocomplete="off"
              value={shown("days")}
              oninput={(e) => type("days", e.currentTarget.value)}
              aria-invalid={problems.days ? "true" : undefined}
              aria-describedby={problems.days ? `${id}-days-e ${id}-days-h` : `${id}-days-h`}
            />
            <p class="help" id="{id}-days-h">{m.analyticsDaysHelp(DAYS)}</p>
            {#if problems.days}<p class="k-field-msg" id="{id}-days-e">{problems.days}</p>{/if}
          </div>
        </div>
      </section>
    </fieldset>
    {#if done}
      <div class="k-callout k-callout--plain" role="status" tabindex="-1" bind:this={saved}>
        <Icon name="check" />{done}
      </div>
    {/if}
    <div class="row">
      {#if changed.length > 0}<span class="muted">{m.unsaved()}</span>{/if}
      <span class="spacer"></span>
      <button type="button" class="k-btn" disabled={changed.length === 0 || save.isPending} onclick={discard}>
        {m.discard()}
      </button>
      <button class="k-btn k-btn--primary" disabled={changed.length === 0 || save.isPending}>
        {save.isPending ? m.saving() : m.analyticsSave()}
      </button>
    </div>
  </form>
{/if}

<style>
  .choice {
    display: grid;
    justify-items: start;
  }
  /* The label is the radio's target: 44 px tall (U6). */
  .choice .k-check {
    min-height: 44px;
  }
  .choice p {
    margin: 0;
    padding-inline-start: 26px; /* under the label's text, past the 18 px control and its 8 px gap */
  }
</style>
