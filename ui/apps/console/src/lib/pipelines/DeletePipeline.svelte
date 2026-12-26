<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The question before a pipeline is deleted: what stays, what stops and how it comes back. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import type { Pipeline } from "./model.ts";
  import { deletePipeline, pipelinesKey } from "./queries.ts";

  let {
    ws,
    pipeline,
    open = $bindable(),
    ondeleted,
  }: { ws: string; pipeline: Pipeline; open: boolean; ondeleted?: () => void } = $props();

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

  $effect(() => {
    // Its state changes while it runs, and would start this again.
    if (open) untrack(() => remove.reset());
  });
</script>

<Confirm
  bind:open
  title={m.deleteTitle({ name: pipeline.name })}
  action={l.remove()}
  danger
  busy={remove.isPending}
  onconfirm={() => remove.mutate(pipeline)}
>
  <p>{m.deleteTables()}</p>
  <p>{m.deleteRuns()} {m.deleteBack()}</p>
  {#if stale}<p role="alert">{m.stale()}</p>{:else if remove.isError}<ErrorState error={remove.error} />{/if}
</Confirm>
