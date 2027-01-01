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
  import { onDestroy, untrack } from "svelte";
  import { MediaQuery } from "svelte/reactivity";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { showSection } from "#lib/frame/sections.svelte.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as em from "#lib/i18n/gen/jobs-edit.ts";
  import * as ep from "#lib/i18n/gen/jobs-edit-page.ts";
  import type { JobFormValues } from "#lib/jobs/form.ts";
  import JobForm from "#lib/jobs/JobForm.svelte";
  import LeaveGuard from "#lib/jobs/LeaveGuard.svelte";
  import { isManaged } from "#lib/jobs/managed.ts";
  import type { Job } from "#lib/jobs/model.ts";
  import { forgetOthers, jobQuery, readSaved } from "#lib/jobs/one.ts";
  import { jobForm, patchOf } from "#lib/jobs/saved.ts";
  import { jobKeys } from "#lib/jobs/keys.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const asked = (name: string) => page.url.searchParams.get(name);
  const name = $derived(page.params.job ?? "");
  const path = $derived(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: name }));
  const job = createQuery(() => ({ ...jobQuery(ws, name), staleTime: 0 }));
  const client = useQueryClient();

  // The form starts from the job as first read and keeps what is typed when a refresh comes. When another job
  // has the address's name by now, what is typed stays with its own job, whose id becomes the address; with nothing
  // typed, or after leaving was agreed to, the form starts anew.
  let values = $state<JobFormValues | undefined>();
  let base = $state<Job | undefined>();
  /** The address `base` was read by. */
  let from = $state("");
  $effect(() => {
    const read = job.data;
    if (!read) return;
    if (untrack(() => base && read.id !== base.id && from === path && changed)) return untrack(toOwn);
    from = path;
    if (read.id === base?.id) return;
    base = read;
    values = jobForm(read);
    conflict = asking = undefined;
    askOpen = false;
    untrack(() => save.reset());
  });
  // Set by a `412`: what to say of the version someone else saved.
  let conflict = $state<string | undefined>();
  // Set by a refused `run_as`: the save to send again as the caller once they say yes.
  let asking = $state<Save | undefined>();
  let askOpen = $state(false);

  type Save = { v: JobFormValues; before: Job; asMe?: () => Promise<string> };
  /** Nothing is lost by leaving: the job is saved, or the way goes to the form's own job. */
  let saved = $state(false);
  function toOwn() {
    if (saved || !base) return;
    saved = true;
    void goto(resolve("/(app)/w/[ws]/jobs/[job]/edit", { ws, job: base.id }), { replace: true }).finally(
      () => (saved = false),
    );
  }
  let left = false;
  onDestroy(() => (left = true));
  const save = createMutation(() => ({
    mutationFn: async ({ v, before, asMe }: Save): Promise<Job> => {
      conflict = undefined;
      const patch = patchOf(v, before);
      if (Object.keys(patch).length === 0) return before;
      const sent = asMe ? { ...patch, run_as: await asMe() } : patch;
      try {
        return body(
          await api.PATCH("/api/v1/w/{ws}/jobs/{job}", {
            params: { path: { ws, job: before.id }, header: ifMatch(before.version) },
            body: sent,
          }),
        );
      } catch (error) {
        if (base?.id !== before.id) throw error;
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
          const { rebase } = await import("#lib/jobs/rebase.ts");
          const fresh = await client.fetchQuery({ ...jobQuery(ws, before.id), staleTime: 0 });
          if (!fresh || !values || base?.id !== fresh.id) throw error;
          // The next Save sends what this person changed against the version now current.
          ({ values, said: conflict } = rebase($state.snapshot(values), before, fresh));
          base = fresh;
        }
        throw error;
      }
    },
    onSuccess: async (j: Job) => {
      // The job's page shows what a read begun after the save says, never the save's own answer: the job may no longer
      // be read by now. When no read says it is there, nothing leads to it.
      await client.invalidateQueries({ queryKey: jobKeys.jobs(ws) });
      const now = await readSaved(client, ws, j.id);
      if (!left && base?.id === j.id && (now || client.getQueryData(jobKeys.job(ws, name)) !== null)) {
        saved = true;
        await goto(resolve("/(app)/w/[ws]/jobs/[job]", { ws, job: j.id }));
      }
      void forgetOthers(client, ws, j.id, j.id);
    },
  }));

  const missing = $derived(job.error instanceof ApiError && job.error.status === 404);
  // What was read before does not show once the job may no longer be read, by its own read or another's: it is then
  // `null` until a read succeeds (`jobQuery`, `forgetAll`). What is typed is kept for then. While the same address is
  // only read again (`forgetOthers`), or that fails, the form stays.
  const held = $derived((job.data === undefined ? from === path : job.data?.id === base?.id) ? base : undefined);
  // The address holds the id: the name shows once the job is read.
  const shown = $derived(held?.name ?? name);
  // The form itself and not the patch, which has no place for what is half typed, such as a parameter without a name.
  const changed = $derived(
    values !== undefined && base !== undefined && JSON.stringify(values) !== JSON.stringify(jobForm(base)),
  );

  const runAsMe = () => import("#lib/jobs/RunAsMe.svelte");
  const empty = () => import("#lib/states/Empty.svelte");
  const jobList = () => import("#lib/jobs/JobList.svelte");
  /** Beside the steps and their settings the list has its place from 1200 px; a narrower page has the way back above
   *  the title instead. */
  const beside = new MediaQuery("(min-width: 1200px)", true);
  showSection("left", () => (beside.current ? { label: em.crumb(), body: jobs } : undefined));
</script>

<svelte:head><title>{ep.editTitle({ name: shown })} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
{#snippet jobs()}
  <Lazy load={jobList} loading={Loading}>
    {#snippet children(JobList)}<JobList {ws} current={name} />{/snippet}
  </Lazy>
{/snippet}

{#snippet notes()}
  {#if conflict !== undefined}
    <p class="k-callout k-callout--warn" role="alert">{conflict}</p>
  {/if}
  {#if base && isManaged(base)}
    <p class="k-callout">
      {em.managedNote()}
      <a href={resolve("/(app)/w/[ws]/projects", { ws })}>{ep.managedLink()}</a>
    </p>
  {/if}
{/snippet}

<!-- A refresh that failed keeps the form and what is typed in it. -->
{#if values && held}
  {@const before = held}
  <JobForm
    bind:values
    {ws}
    title={before.name}
    lead={isManaged(before) ? undefined : changed ? em.formUnsaved() : ep.editSub({ next: before.current_version + 1 })}
    help={isManaged(before) ? undefined : ep.editRunAs({ who: before.run_as.name ?? before.run_as.id })}
    back={beside.current ? undefined : { href: path, label: before.name }}
    cancel={path}
    start={{
      step: asked("step"),
      // Counted in the version that ran: in another one it may be other SQL.
      statement: Number(asked("version")) === before.current_version ? Number(asked("statement")) : 0,
    }}
    {changed}
    busy={save.isPending}
    {saved}
    readonly={isManaged(before)}
    error={conflict !== undefined || askOpen ? null : save.error}
    {notes}
    onsubmit={async () => values && save.mutateAsync({ v: $state.snapshot(values), before })}
  />
{:else}
  <!-- What is typed waits for the job to be read again. -->
  <LeaveGuard {changed} {saved} />
  <div class="k-page">
    <PageHead
      title={missing ? em.notFoundTitle() : shown}
      back={{ href: resolve("/(app)/w/[ws]/jobs", { ws }), label: em.crumb() }}
    />
    {#if missing}
      <Lazy load={empty}>
        {#snippet children(Empty)}
          <Empty title={em.notFoundTitle()} body={em.notFoundBody()} icon="search" />
        {/snippet}
      </Lazy>
    {:else if job.isError}
      <ErrorState read error={job.error} onRetry={() => job.refetch()} />
    {:else}
      <Loading lines={6} />
    {/if}
  </div>
{/if}

{#if asking && held}
  {@const ask = asking}
  <Lazy load={runAsMe} loading={Loading}>
    {#snippet children(RunAsMe)}
      <RunAsMe
        bind:open={askOpen}
        who={ask.before.run_as.name ?? ask.before.run_as.id}
        busy={save.isPending}
        onconfirm={(asMe) => {
          askOpen = false;
          save.mutate({ ...ask, asMe });
        }}
      />
    {/snippet}
  </Lazy>
{/if}
