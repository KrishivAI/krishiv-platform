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
  import { untrack } from "svelte";
  import { api, body } from "#lib/api/client.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import { definitionOf, emptyJobForm, type JobFormValues } from "#lib/jobs/form.ts";
  import JobForm from "#lib/jobs/JobForm.svelte";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { readFile } from "#lib/sql/files.ts";
  import { pathProblem, tabName } from "#lib/sql/saved.ts";

  const ws = $derived(page.params.ws ?? "");
  const client = useQueryClient();
  let values = $state<JobFormValues>(emptyJobForm());

  const from = $derived(page.url.searchParams.get("file") ?? "");
  let filling = $state<"reading" | "filled" | "failed">();
  $effect(() => {
    const [w, path] = [ws, from];
    let current = true;
    if (path === "") filling = undefined;
    else untrack(() => void fill(w, path, () => current));
    return () => void (current = false);
  });
  // What the person typed while the file was read stays.
  async function fill(w: string, path: string, current: () => boolean): Promise<void> {
    filling = "reading";
    try {
      if (pathProblem(path)) throw new Error("not a path of My files");
      const { text } = await readFile(w, path);
      if (!current()) return;
      if (values.name === "")
        values.name = tabName(path)
          .replace(/\.sql$/i, "")
          .slice(0, 128);
      const task = values.tasks[0];
      if (task?.kind === "sql" && task.statements.length === 1 && task.statements[0] === "") task.statements = [text];
      filling = "filled";
    } catch {
      if (current()) filling = "failed";
    }
  }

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
  <p role="status" class="sub">
    {#if filling === "reading"}{em.fileReading({ name: tabName(from) })}
    {:else if filling === "filled"}{em.fileFilled({ name: tabName(from) })}{/if}
  </p>
  {#if filling === "failed"}<p role="alert" class="k-callout k-callout--warn">
      {em.fileFailed({ name: tabName(from) })}
    </p>{/if}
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
