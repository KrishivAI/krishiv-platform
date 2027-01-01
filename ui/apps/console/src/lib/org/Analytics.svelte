<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Product analytics, a section of the form of the organization's settings page: record events or not, and how long
     they are kept. The page's one save bar saves it through `check` and `save`. Each changed setting is its own `PUT`
     with `If-Match`; a `412` says what the other admin set and keeps what was chosen.
     "Delete all events" is not shown: it has no route yet. -->
<script lang="ts">
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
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
  import Field from "#lib/ui/Field.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";

  let {
    count = $bindable(0),
    ontype,
  }: {
    /** How many of the settings are changed and not saved. */
    count?: number;
    /** Called when a setting is changed. */
    ontype: () => void;
  } = $props();

  const settings = createQuery(() => analyticsQuery());
  $effect(() => getLive()?.watch(["setting.update"]));
  const client = useQueryClient();
  const id = $props.id();

  // What is typed, per field, with the version it is based on.
  let edits = $state<Partial<Record<AnalyticsField, { text: string; version: number }>>>({});
  let problems = $state<Partial<Record<AnalyticsField, string>>>({});

  const base = (f: AnalyticsField): string => String(settings.data?.[f].value ?? "");
  const shown = (f: AnalyticsField): string => edits[f]?.text ?? base(f);
  const changed = $derived(ANALYTICS_FIELDS.filter((f) => edits[f] !== undefined && edits[f]?.text !== base(f)));
  $effect(() => {
    count = changed.length;
  });

  function type(f: AnalyticsField, text: string) {
    edits[f] = { text, version: edits[f]?.version ?? settings.data?.[f].version ?? 0 };
    delete problems[f];
    ontype();
  }

  /** Forgets what was changed; the id of the first control that was, for the focus. */
  export function discard(): string | undefined {
    const first = changed[0];
    edits = {};
    problems = {};
    return first && `${id}-${first}`;
  }

  /** Whether every changed setting can be saved; what is wrong is said at its field. */
  export function check(): boolean {
    problems = {};
    for (const f of changed) {
      const parsed = parseAnalytics(f, shown(f));
      if (!parsed.ok) problems[f] = parsed.problem;
    }
    return Object.keys(problems).length === 0;
  }

  /** Says at the field why its save was refused, or returns it for the page when it is about no field. */
  async function refused(f: AnalyticsField, error: unknown): Promise<string | undefined> {
    if (error instanceof ApiError && error.status === 412) {
      const fresh = await settings.refetch();
      const edit = edits[f];
      if (fresh.isError || !fresh.data || !edit) return m.failed({ reason: error.message });
      if (sameAnalytics(f, edit.text, fresh.data[f].value)) {
        delete edits[f]; // they set what was chosen here
      } else {
        edit.version = fresh.data[f].version;
        problems[f] = m.stale({ value: analyticsWord(f, String(fresh.data[f].value)) });
      }
    } else if (error instanceof ApiError && error.status === 400) {
      problems[f] = error.message;
    } else {
      return m.failed({ reason: error instanceof Error ? error.message : String(error) });
    }
    return undefined;
  }

  /** Saves each change with a call of its own: what saved stays saved, what was refused keeps its text. Returns the
   * failures that are about no field. */
  export async function save(): Promise<string[]> {
    const failures: string[] = [];
    for (const f of [...changed]) {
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
        const failure = await refused(f, error);
        if (failure) failures.push(failure);
      }
    }
    return failures;
  }
</script>

{#snippet help()}
  <p>{m.analyticsHelp()}</p>
  <p>{m.analyticsWhere()}</p>
{/snippet}

<section class="k-panel" aria-labelledby="{id}-a">
  <div class="k-panel-head">
    <h2 id="{id}-a">{m.analytics()}</h2>
    <HelpTip topic={m.analytics()} {help} />
  </div>
  <div class="k-panel-body stack">
    {#if settings.isPending}
      <Loading lines={3} stage={m.analyticsLoading()} />
    {:else if !settings.data}
      <ErrorState read error={settings.error} onRetry={() => settings.refetch()} />
    {:else}
      <div class="k-field" class:k-field--error={problems.events}>
        <label class="k-switch">
          <input
            id="{id}-events"
            type="checkbox"
            role="switch"
            checked={shown("events") === "on"}
            onchange={(e) => type("events", e.currentTarget.checked ? "on" : "off")}
            aria-invalid={problems.events ? "true" : undefined}
            aria-describedby={problems.events ? `${id}-events-h ${id}-events-e` : `${id}-events-h`}
          />
          {m.analyticsEvents()}
        </label>
        <p class="help" id="{id}-events-h">{m.analyticsRule()}</p>
        {#if problems.events}<p class="k-field-msg" id="{id}-events-e">{problems.events}</p>{/if}
      </div>
      <Field id="{id}-days" label={m.analyticsDays()} help={m.analyticsDaysHelp(DAYS)} error={problems.days}>
        {#snippet control(at)}
          <input
            class="k-input"
            {...at}
            inputmode="numeric"
            autocomplete="off"
            value={shown("days")}
            oninput={(e) => type("days", e.currentTarget.value)}
          />
        {/snippet}
      </Field>
    {/if}
  </div>
</section>
