<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- New job, `/w/{ws}/jobs/new`: `POST …/jobs` with the definition
     of version 1 (the client adds the Idempotency-Key), then the job's page. A refusal names its fields
     (`KRISHIV_JOB_DEFINITION_INVALID`, `KRISHIV_JOB_CYCLE` at JSON pointers; `KRISHIV_JOB_NAME_TAKEN` at the name). -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { jobSegment } from "#lib/jobs/address.ts";
  import { definitionOf, emptyJobForm, type JobFormValues } from "#lib/jobs/form.ts";
  import JobForm from "#lib/jobs/JobForm.svelte";
  import { keys } from "#lib/query.ts";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  let values = $state<JobFormValues>(emptyJobForm());

  const create = createMutation(() => ({
    mutationFn: async (v: JobFormValues) =>
      body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws } },
          body: { name: v.name.trim(), definition: definitionOf(v) },
        }),
      ),
    onSuccess: async (job: { id: string; name: string }) => {
      await client.invalidateQueries({ queryKey: keys.jobs(ws) });
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: jobSegment(job) }));
    },
  }));
</script>

<svelte:head><title>{em.newTitle()} · {ws} · {frame.productName()}</title></svelte:head>
<div class="k-page">
  <nav class="qy-crumb" aria-label={frame.productName()}>
    <a href={resolve("/(app)/w/[ws]/jobs", { ws })}>{em.crumb()}</a>
    <span aria-hidden="true">/</span>
    <span>{em.newTitle()}</span>
  </nav>
  <div class="k-page-head">
    <div>
      <h1>{em.newTitle()}</h1>
      <p class="sub">{em.newSub()}</p>
    </div>
  </div>
  <JobForm
    bind:values
    {ws}
    editing={false}
    busy={create.isPending}
    error={create.error}
    onsubmit={() => create.mutateAsync($state.snapshot(values))}
  >
    {#snippet cancel()}<a class="k-btn" href={resolve("/(app)/w/[ws]/jobs", { ws })}>{em.cancelEdit()}</a>{/snippet}
  </JobForm>
</div>
