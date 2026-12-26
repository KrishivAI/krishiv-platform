<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The job form's values so far, beside the form (from 1280 px, `jobs.css`): name, tasks, schedules and compute. It
     repeats the fields and has nothing of its own, so it is not announced as they change. -->
<script lang="ts">
  import { computeText } from "#lib/jobs/compute-choice.ts";
  import type { JobFormValues } from "#lib/jobs/form.ts";
  import { repeatText } from "#lib/jobs/schedule-text.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";

  let { values }: { values: Readonly<JobFormValues> } = $props();
  const id = $props.id();
</script>

<section class="k-panel jb-summary" aria-labelledby="{id}-h">
  <div class="k-panel-head"><h2 id="{id}-h">{em.summary()}</h2></div>
  <div class="k-panel-body">
    <dl>
      <div>
        <dt>{em.colName()}</dt>
        <dd>{values.name.trim() || em.summaryUnnamed()}</dd>
      </div>
      <div>
        <dt>{em.summaryTasks()}</dt>
        {#each values.tasks as task, i (i)}<dd class="mono">{task.key.trim() || em.formTaskUnnamed()}</dd>{/each}
      </div>
      <div>
        <dt>{em.formWhen()}</dt>
        {#each values.triggers as t, i (i)}
          <dd>{em.summarySchedule({ when: repeatText(t.expression, locale()), zone: t.timeZone })}</dd>
        {:else}
          <dd>{em.summaryManual()}</dd>
        {/each}
      </div>
      <div>
        <dt>{em.formCompute()}</dt>
        <dd>{computeText(values.compute)}</dd>
      </div>
    </dl>
  </div>
</section>
