<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- New job, `/w/{ws}/jobs/new`: `POST …/jobs` with the definition
     of version 1 (the client adds the Idempotency-Key), then the job's page. A refusal names its fields
     (`KRISHIV_JOB_DEFINITION_INVALID`, `KRISHIV_JOB_CYCLE` at JSON pointers; `KRISHIV_JOB_NAME_TAKEN` at the name).
     `?file=` (Schedule in the SQL editor) fills the name and the first statement from a file of My files. -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { definitionOf, emptyJobForm, type JobFormValues } from "#lib/jobs/form.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  let values = $state<JobFormValues>(emptyJobForm());

  const from = $derived(page.url.searchParams.get("file"));
  let note = $state("");

  const create = createMutation(() => ({
    mutationFn: async (v: JobFormValues) =>
      body(
        await api.POST("/api/v1/w/{ws}/jobs", {
          params: { path: { ws } },
          body: { name: v.name.trim(), definition: definitionOf(v) },
        }),
      ),
    onSuccess: async (job: { id: string }) => {
      await client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id }));
    },
  }));
</script>

<svelte:head><title>{em.newTitle()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={em.newTitle()}
    back={{ href: resolve("/(app)/w/[ws]/jobs", { ws }), label: em.crumb() }}
    help={em.formRunAs()}
  />
  {#if from}
    <!-- Here from the start: a screen reader announces only what changes in a live region it already knows. -->
    <p role="status" class="sub">{note}</p>
    {#await import("#lib/jobs/FromFile.svelte") then file}
      <file.default {ws} {from} bind:values bind:note />
    {:catch}
      <p role="alert" class="k-callout k-callout--warn">{frame.errorBody()}</p>
    {/await}
  {/if}
  <Lazy load={() => import("#lib/jobs/JobForm.svelte")} loading={Loading}>
    {#snippet children(JobForm)}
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
    {/snippet}
  </Lazy>
</div>
