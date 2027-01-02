<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The two ends of a slot that Krishiv made and lost control of: dropped on the source, or taken off the list after a
     person looked there. Both are confirmed by the slot's name; the drop is waited for, as the source may refuse it. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/livechanges.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import { untilEnded } from "./external.ts";
  import type { Slot } from "./slots.ts";

  let {
    ws,
    slot,
    how,
    open = $bindable(),
    onchanged,
  }: { ws: string; slot: Slot; how: "drop" | "handled"; open: boolean; onchanged: () => unknown } = $props();

  const leaving = new AbortController();
  $effect(() => () => leaving.abort());
  const end = createMutation(() => ({
    mutationFn: async (): Promise<"done" | "slow"> => {
      const params = { path: { ws, slot: slot.id } };
      const named = { slot_name: slot.slot_name };
      if (how === "handled") {
        await api.POST("/api/v1/w/{ws}/cdc/slots/{slot}:mark-handled", { params, body: named });
        return "done";
      }
      const op = body(await api.POST("/api/v1/w/{ws}/cdc/slots/{slot}:drop", { params, body: named }));
      const ended = await untilEnded(ws, op, leaving.signal);
      if (!ended) return "slow";
      if (ended.state !== "succeeded") throw new ApiError(0, ended.error);
      return "done";
    },
    onSuccess: (result) => {
      if (result === "done") open = false;
    },
    // A drop that failed may have changed why the slot is orphaned.
    onSettled: () => onchanged(),
  }));
</script>

<Confirm
  bind:open
  title={how === "drop" ? m.dropTitle({ name: slot.slot_name }) : m.handledTitle({ name: slot.slot_name })}
  action={how === "drop" ? m.drop() : m.handled()}
  danger={how === "drop"}
  busy={end.isPending}
  typed={slot.slot_name}
  typedLabel={m.typeName({ name: slot.slot_name })}
  onconfirm={() => end.mutate()}
>
  <p>{how === "drop" ? m.dropBody() : m.handledBody()}</p>
  {#if end.isPending && how === "drop"}<p role="status">{m.dropping()}</p>{/if}
  {#if end.data === "slow"}<p role="status">{m.dropSlow()}</p>{/if}
  {#if end.isError}
    <ErrorState error={end.error} title={how === "drop" ? m.dropFailed() : m.handledFailed()} />
  {/if}
</Confirm>
