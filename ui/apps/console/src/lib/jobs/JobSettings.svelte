<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A job's settings in the section at the right (under the page on a phone), and the ways to what they leave out. -->
<script lang="ts">
  import "#lib/frame/row-details.css";
  import * as m from "#lib/i18n/gen/jobs.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import { computeText } from "#lib/jobs/compute-choice.ts";
  import { principalText, type Job } from "#lib/jobs/model.ts";
  import { overlapText, retryText, startsText } from "#lib/jobs/settings.ts";

  let { job, view }: { job: Job; /** The address of one of the job's other views. */ view: (tab: string) => string } =
    $props();

  const triggers = $derived(job.definition.triggers ?? []);
  const overlap = $derived(overlapText(triggers));
</script>

<!-- eslint-disable svelte/no-navigation-without-resolve -- the page resolved it -->
<dl class="rd-set jb-set">
  <div>
    <dt>{m.setStarts()}</dt>
    {#each startsText(triggers, locale()) as line, i (i)}<dd>{line}</dd>{/each}
  </div>
  <div>
    <dt>{m.setRunsOn()}</dt>
    <dd>{computeText(job.definition.compute ?? "auto")}</dd>
  </div>
  {#if overlap}
    <div>
      <dt>{m.setOverlap()}</dt>
      <dd>{overlap}</dd>
    </div>
  {/if}
  <div>
    <dt>{m.setRetry()}</dt>
    <dd>{retryText(job.definition.tasks)}</dd>
  </div>
  <div>
    <dt>{m.factRunsAs()}</dt>
    <dd>{principalText(job.run_as)}</dd>
  </div>
  <div>
    <dt>{m.setWho()}</dt>
    <dd><a href={view("access")}>{m.seeWho()}</a></dd>
  </div>
</dl>
<nav class="k-links jb-set-more" aria-label={m.tabsLabel()}>
  <ul>
    <li><a href={view("tasks")}>{m.seeSteps()}</a></li>
    <li><a href={view("settings")}>{m.seeVersions()}</a></li>
  </ul>
</nav>
