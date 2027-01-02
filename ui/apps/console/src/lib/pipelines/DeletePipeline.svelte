<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The question before a pipeline is deleted: what stays, what stops and how it comes back. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as s from "#lib/i18n/gen/pipelines-slots.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import type { Pipeline } from "./model.ts";
  import { deletePipeline, pipelinesKey } from "./queries.ts";
  import { slotsAtStake, type SlotAtStake } from "./slots.ts";
  import SlotStake from "./SlotStake.svelte";

  let {
    ws,
    pipeline,
    open = $bindable(),
    ondeleted,
  }: { ws: string; pipeline: Pipeline; open: boolean; ondeleted?: () => void } = $props();

  const client = useQueryClient();
  /** The slots on a source that go with it, once the server has asked for their name. */
  let slots = $state.raw<SlotAtStake[]>([]);
  const slot = $derived(slots[0]?.name);
  const remove = createMutation(() => ({
    mutationFn: (p: Pipeline) => deletePipeline(ws, p, slot),
    onSuccess: () => {
      open = false;
      ondeleted?.();
    },
    onError: (error) => {
      const asked = slotsAtStake(error);
      if (asked.length > 0) slots = asked;
    },
    // A refusal as stale is followed by the new state too, so that the next press can succeed.
    onSettled: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));
  const stale = $derived(remove.error instanceof ApiError && remove.error.status === 412);
  const asks = $derived(slotsAtStake(remove.error).length > 0);

  $effect(() => {
    // Its state changes while it runs, and would start this again.
    if (!open) return;
    untrack(() => {
      remove.reset();
      slots = [];
    });
  });
</script>

<Confirm
  bind:open
  title={m.deleteTitle({ name: pipeline.name })}
  action={l.remove()}
  danger
  busy={remove.isPending}
  {...slot === undefined ? {} : { typed: slot, typedLabel: s.typeName({ name: slot }) }}
  onconfirm={() => remove.mutate(pipeline)}
>
  <p>{m.deleteTables()}</p>
  <p>{m.deleteRuns()} {m.deleteBack()}</p>
  {#if slot !== undefined}
    <div class="stack" role="alert">
      <p>{s.deleteBody({ slot })}</p>
      <SlotStake {slots} />
    </div>
  {/if}
  {#if stale}<p role="alert">{m.stale()}</p>{:else if remove.isError && !asks}<ErrorState error={remove.error} />{/if}
</Confirm>
