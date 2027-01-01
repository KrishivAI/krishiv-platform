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
  import { onDestroy, untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { definitionOf, emptyJobForm, emptyTrigger, type JobFormValues } from "#lib/jobs/form.ts";
  import JobForm from "#lib/jobs/JobForm.svelte";
  import LeaveGuard from "#lib/jobs/LeaveGuard.svelte";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { followOwnZone } from "#lib/jobs/own-zone.svelte.ts";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { ownZone } from "#lib/zones.ts";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  const list = $derived(resolve("/(app)/w/[ws]/jobs", { ws }));
  const from = $derived(page.url.searchParams.get("file"));
  // As a job mostly is: with a schedule, and its steps still to add. A file is the first step.
  const empty = emptyJobForm();
  const first: JobFormValues = {
    ...empty,
    tasks: untrack(() => from) ? empty.tasks : [],
    triggers: [emptyTrigger(ownZone())],
  };
  let values = $state(structuredClone(first));
  /** The form before the person typed in it: with what the file filled in. */
  let start = $state(first);
  followOwnZone(() => [...start.triggers, ...values.triggers]);
  const changed = $derived(JSON.stringify(values) !== JSON.stringify(start));
  let note = $state("");

  const jobList = () => import("#lib/jobs/JobList.svelte");
  /** Beside the steps and their settings the list has its place from 1200 px; a narrower page has the way back above
   *  the title instead. */
  const beside = new MediaQuery("(min-width: 1200px)", true);
  showSection("left", () => (beside.current ? { label: em.crumb(), body: jobs } : undefined));

  let saved = $state(false);
  let left = false;
  onDestroy(() => (left = true));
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
      if (left) return;
      saved = true;
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: job.id }));
    },
  }));
</script>

<svelte:head><title>{em.newTitle()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
{#snippet jobs()}
  <Lazy load={jobList} loading={Loading}>
    {#snippet children(JobList)}<JobList {ws} current="" />{/snippet}
  </Lazy>
{/snippet}

{#snippet file()}
  <!-- Here from the start: a screen reader announces only what changes in a live region it already knows. -->
  <p role="status" class="sub">{note}</p>
  {#if from}
    {#await import("#lib/jobs/FromFile.svelte") then file}
      <file.default {ws} {from} bind:values bind:start bind:note />
    {:catch}
      <p role="alert" class="k-callout k-callout--warn">{frame.errorBody()}</p>
    {/await}
  {/if}
{/snippet}

<LeaveGuard {changed} {saved} />
<JobForm
  bind:values
  {ws}
  title={em.newTitle()}
  help={em.formRunAs()}
  back={beside.current ? undefined : { href: list, label: em.crumb() }}
  cancel={list}
  {...from ? { notes: file, start: { step: "main", statement: 1 } } : {}}
  busy={create.isPending}
  error={create.error}
  onsubmit={() => create.mutateAsync($state.snapshot(values))}
/>
