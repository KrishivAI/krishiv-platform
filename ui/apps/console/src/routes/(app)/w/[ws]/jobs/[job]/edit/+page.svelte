<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Edit a job, `/w/{ws}/jobs/{job}/edit`: the form of the
     current version; Save sends only what changed as a merge patch with `If-Match` of the `version` read (a new
     `definition` makes the next version, a rename alone does not). A `412` keeps what was typed and says someone
     saved in between: the job's page shows their version, and the next Save goes against it. Runs already started
     keep the version they started on. A job that runs as someone else saves only if it runs as the saver from then on
     (`403 KRISHIV_JOB_RUN_AS_NOT_ALLOWED`): the page asks, then sends the same change with `run_as` the caller. A job
     that a project deploys shows here but cannot be changed (`KRISHIV_JOB_MANAGED_BY_PROJECT`). -->
<script lang="ts">
  import "#lib/queries/queries.css";
  import "#lib/jobs/jobs.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import * as ep from "#lib/i18n/gen/jobs-edit-page.ts";
  import type { JobFormValues } from "#lib/jobs/form.ts";
  import { isManaged } from "#lib/jobs/managed.ts";
  import type { Job } from "#lib/jobs/model.ts";
  import { jobQuery } from "#lib/jobs/queries.ts";
  import { jobForm, patchOf } from "#lib/jobs/saved.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.job ?? "");
  const job = createQuery(() => ({ ...jobQuery(ws, name), staleTime: 0 }));
  const client = useQueryClient();

  // The form starts from the job as first read and keeps what is typed when a refresh comes.
  let values = $state<JobFormValues | undefined>();
  let base = $state<Job | undefined>();
  $effect(() => {
    if (job.data && !base) {
      base = job.data;
      values = jobForm(job.data);
    }
  });
  // Set by a `412`: the version someone else saved.
  let conflict = $state<number | undefined>();
  // Set by a refused `run_as`: the save to send again as the caller once they say yes.
  let asking = $state<{ v: JobFormValues; before: Job } | undefined>();
  let askOpen = $state(false);

  type Save = { v: JobFormValues; before: Job; asMe?: boolean };
  const save = createMutation(() => ({
    mutationFn: async ({ v, before, asMe = false }: Save): Promise<Job> => {
      conflict = undefined;
      const patch = patchOf(v, before);
      if (Object.keys(patch).length === 0) return before;
      const sent = asMe ? { ...patch, run_as: (await client.fetchQuery(meQuery())).id } : patch;
      try {
        return body(
          await api.PATCH("/api/v1/w/{ws}/jobs/{job}", {
            params: { path: { ws, job: before.id }, header: ifMatch(before.version) },
            body: sent,
          }),
        );
      } catch (error) {
        if (
          !asMe &&
          error instanceof ApiError &&
          error.status === 403 &&
          error.code === "KRISHIV_JOB_RUN_AS_NOT_ALLOWED"
        ) {
          asking = { v, before };
          askOpen = true;
        }
        if (error instanceof ApiError && error.status === 412) {
          const fresh = await jobQuery(ws, before.id).queryFn();
          client.setQueryData(jobKeys.job(ws, fresh.id), fresh);
          // The next Save sends this person's form against the version now current.
          base = fresh;
          conflict = fresh.current_version;
        }
        throw error;
      }
    },
    onSuccess: async (j: Job) => {
      client.setQueryData(jobKeys.job(ws, j.id), j);
      await client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
      await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: j.id }));
    },
  }));

  const missing = $derived(job.error instanceof ApiError && job.error.status === 404);
  // The address holds the id: the name shows once the job is read.
  const shown = $derived(base?.name ?? name);
  const title = $derived(ep.editTitle({ name: shown }));
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={missing ? em.notFoundTitle() : title}
    crumbs={[
      { href: resolve("/(app)/w/[ws]/jobs", { ws }), label: em.crumb() },
      { href: resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: name }), label: shown },
    ]}
    lead={base && !isManaged(base) ? ep.editSub({ next: base.current_version + 1 }) : undefined}
    help={base && !isManaged(base) ? ep.editRunAs({ who: base.run_as.name ?? base.run_as.id }) : undefined}
  />
  {#if missing}
    <Empty title={em.notFoundTitle()} body={em.notFoundBody()} icon="search" />
  {:else if job.isError}
    <ErrorState read error={job.error} onRetry={() => job.refetch()} />
  {:else if !values || !base}
    <Loading lines={6} />
  {:else}
    {@const before = base}
    {#if conflict !== undefined}
      <p class="k-callout k-callout--warn" role="alert">{ep.editConflict({ current: conflict })}</p>
    {/if}
    {#if isManaged(before)}
      <p class="k-callout">
        {em.managedNote()}
        <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{ep.managedLink()}</a>
      </p>
    {/if}
    <Lazy load={() => import("#lib/jobs/JobForm.svelte")} loading={Loading}>
      {#snippet children(Form)}
        {#if values}
          <!-- Inside Lazy: the Reload button of a form that did not load stays usable for a managed job. -->
          <fieldset class="jb-readonly" disabled={isManaged(before)}>
            <Form
              bind:values
              {ws}
              editing={true}
              start={{
                step: page.url.searchParams.get("step"),
                statement: Number(page.url.searchParams.get("statement")),
              }}
              busy={save.isPending}
              error={conflict !== undefined || askOpen ? null : save.error}
              onsubmit={async () => values && save.mutateAsync({ v: $state.snapshot(values), before })}
            >
              {#snippet cancel()}
                <a class="k-btn" href={resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: name })}>{em.cancelEdit()}</a>
              {/snippet}
            </Form>
          </fieldset>
        {/if}
      {/snippet}
    </Lazy>
  {/if}
</div>

{#if asking}
  {@const ask = asking}
  <Confirm
    bind:open={askOpen}
    title={em.runAsTitle()}
    action={em.runAsAction()}
    busy={save.isPending}
    onconfirm={() => {
      askOpen = false;
      save.mutate({ ...ask, asMe: true });
    }}
  >
    <p>{em.runAsBody({ who: ask.before.run_as.name ?? ask.before.run_as.id })}</p>
  </Confirm>
{/if}
