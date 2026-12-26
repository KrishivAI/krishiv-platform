<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- What broke a run: the first failed task, its error class and its last error line, first on the run page. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import * as jobs from "#lib/i18n/gen/jobs.ts";
  import * as m from "#lib/i18n/gen/jobs-run.ts";
  import Icon from "#lib/ui/Icon.svelte";
  import { failureLineQuery } from "./log.ts";
  import type { Attempt } from "./model.ts";

  type Props = {
    ws: string;
    run: string;
    /** The job to open in the editor; none when it was deleted. */
    job?: string;
    failure: Attempt;
  };
  let { ws, run, job, failure }: Props = $props();

  // Without the line the class still says what happened, so a failed read shows nothing of its own.
  const line = createQuery(() =>
    failureLineQuery(
      failure.started_at
        ? { ws, run, task: failure.task_key, pass: failure.repair_pass, attempt: failure.attempt }
        : undefined,
    ),
  );
  const query = $derived(line.data?.queryId ?? failure.query_ids.at(-1));
</script>

<section class="k-callout k-callout--err jb-failure" aria-labelledby="jb-failure-title">
  <Icon name="warn" />
  <div>
    <h2 id="jb-failure-title">{m.taskFailed({ task: failure.task_key })}</h2>
    {#if line.data}<p class="jb-failure-text">{line.data.text}</p>{/if}
    {#if failure.error_class}
      <p><code class="qy-error">{failure.error_class}</code></p>
    {:else if !line.data}
      <p>{jobs.failureNoClass()}</p>
    {/if}
    {#if query || job}
      <p class="jb-failure-links">
        {#if query}<a href={resolve("/(app)/w/[ws]/queries/[id]", { ws, id: query })}>{m.failedQuery()}</a>{/if}
        {#if job}<a href={resolve("/(app)/w/[ws]/jobs/[job]/edit", { ws, job })}>{m.openEditor()}</a>{/if}
      </p>
    {/if}
  </div>
</section>
