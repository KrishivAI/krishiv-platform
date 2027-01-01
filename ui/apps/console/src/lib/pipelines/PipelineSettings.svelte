<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A pipeline's settings in the section at the right (under the page on a phone), and the ways to where they change. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import * as jobs from "#lib/i18n/gen/jobs.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines-page.ts";
  import * as p from "#lib/i18n/gen/pipelines.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import type { Pipeline } from "./model.ts";
  import { principalText } from "./people.ts";
  import { versionQuery } from "./queries.ts";
  import { draftOf, lagText, type TriggerState } from "./triggers.ts";

  let {
    ws,
    pipeline,
    me,
    triggers,
    live,
    editable,
    view,
  }: {
    ws: string;
    pipeline: Pipeline;
    me: string | undefined;
    /** Absent while they are not read, or when nothing is live that they could start. */
    triggers: readonly TriggerState[] | undefined;
    /** The number of the version that is live, once it is known. */
    live: number | undefined;
    editable: boolean;
    /** The address of one of the pipeline's other views. */
    view: (tab: string) => string;
  } = $props();

  const loc = $derived(locale());
  // Only who may change the pipeline gets the names of its files.
  const version = createQuery(() => ({
    ...versionQuery(ws, pipeline.id, pipeline.current_version),
    enabled: editable,
  }));
  const files = $derived(version.data?.files ?? []);
  const sql = $derived(files.filter((f) => f.path.toLowerCase().endsWith(".sql")).length);

  function startsText({ trigger }: TriggerState): string {
    const draft = draftOf(trigger);
    if (draft.kind === "cron")
      return jobs.setSchedule({ repeat: repeatText(draft.values.expression, loc), zone: draft.values.timeZone });
    if ("seconds" in trigger) return m.setLag({ lag: lagText(trigger.seconds, loc) });
    return m.setOther({ kind: trigger.kind });
  }
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- the page resolved it -->
<dl class="jb-set">
  {#if triggers}
    <div>
      <dt>{m.setUpdates()}</dt>
      {#each triggers as t, i (i)}<dd>{startsText(t)}</dd>{:else}<dd>{m.setByHand()}</dd>{/each}
    </div>
  {/if}
  <div>
    <dt>{p.runsAsLabel()}</dt>
    <dd>{principalText(pipeline.run_as, me)}</dd>
  </div>
  <div>
    <dt>{l.colOwner()}</dt>
    <dd>{principalText(pipeline.owner, me)}</dd>
  </div>
  {#if live !== undefined || pipeline.state === undefined}
    <div>
      <dt>{m.setLive()}</dt>
      <dd>{live === undefined ? m.setLiveNone() : m.setVersion({ number: String(live) })}</dd>
      {#if live !== pipeline.current_version}
        <dd class="jb-set-note">{m.setSaved({ number: String(pipeline.current_version) })}</dd>
      {/if}
    </div>
  {/if}
  {#if files.length > 0}
    <div>
      <dt>{m.setFiles()}</dt>
      {#if sql > 0}<dd>{m.sqlFiles({ count: sql })}</dd>{/if}
      {#if files.length > sql}
        <dd class={sql > 0 ? "jb-set-note" : undefined}>
          {sql > 0 ? m.otherFiles({ count: files.length - sql }) : m.files({ count: files.length })}
        </dd>
      {/if}
    </div>
  {/if}
</dl>
<nav class="k-links" aria-label={p.viewsLabel()}>
  <ul>
    <li><a href={view("schedule")}>{m.seeSchedule()}</a></li>
    <li><a href={view("versions")}>{m.seeVersions()}</a></li>
    <li><a href={view("settings")}>{m.seeSettings()}</a></li>
  </ul>
</nav>
