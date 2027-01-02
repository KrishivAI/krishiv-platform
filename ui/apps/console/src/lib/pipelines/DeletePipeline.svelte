<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The question before a pipeline is deleted: what stays, what stops and how it comes back. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import { close } from "#lib/i18n/gen/dialog.ts";
  import * as c from "#lib/i18n/gen/pipelines-copy.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import type { Pipeline } from "./model.ts";
  import { deletePipeline, pipelinesKey } from "./queries.ts";

  let {
    ws,
    pipeline,
    me,
    open = $bindable(),
    ondeleted,
  }: { ws: string; pipeline: Pipeline; me?: string | undefined; open: boolean; ondeleted?: () => void } = $props();

  const client = useQueryClient();
  const remove = createMutation(() => ({
    mutationFn: (p: Pipeline) => deletePipeline(ws, p),
    onSuccess: () => {
      open = false;
      ondeleted?.();
    },
    // A refusal as stale is followed by the new state too, so that the next press can succeed.
    onSettled: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));
  const stale = $derived(remove.error instanceof ApiError && remove.error.status === 412);

  // A copy that is at work cannot be deleted now, and pressing again would not help.
  const refused = $derived(remove.error instanceof ApiError ? remove.error.body?.class : undefined);
  const atWork = $derived(
    !pipeline.copy
      ? undefined
      : refused === "KRISHIV_PIPELINE_RUN_ACTIVE"
        ? c.runs()
        : refused === "KRISHIV_PIPELINE_DEPLOY_RUNNING"
          ? c.deploys()
          : undefined,
  );
  const title = $derived(
    !pipeline.copy
      ? m.deleteTitle({ name: pipeline.name })
      : pipeline.owner.id === me
        ? c.deleteYours()
        : c.deleteTheirs(),
  );

  $effect(() => {
    // Its state changes while it runs, and would start this again.
    if (open) untrack(() => remove.reset());
  });
</script>

{#snippet closeIt()}
  <button type="button" class="k-btn" onclick={() => (open = false)}>{close()}</button>
{/snippet}

{#if atWork}
  <FormDialog bind:open {title} look="small" other={closeIt}><p role="alert">{atWork}</p></FormDialog>
{:else}
  <Confirm
    bind:open
    {title}
    action={l.remove()}
    danger
    busy={remove.isPending}
    onconfirm={() => remove.mutate(pipeline)}
  >
    {#if pipeline.copy}<p>{c.deleteBody()}</p>
    {:else}
      <p>{m.deleteTables()}</p>
      <p>{m.deleteRuns()} {m.deleteBack()}</p>
    {/if}
    {#if stale}<p role="alert">{m.stale()}</p>{:else if remove.isError}<ErrorState error={remove.error} />{/if}
  </Confirm>
{/if}
