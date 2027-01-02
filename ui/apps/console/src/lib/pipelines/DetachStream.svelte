<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Takes one table out of its pipeline's live changes, confirmed by its name in the source. The target table stays.
     It is put on the page to open it. -->
<script lang="ts">
  import { createMutation } from "@tanstack/svelte-query";
  import { retryKey } from "#lib/api/retry-key.ts";
  import { serverProblems } from "#lib/catalog/connection-values.ts";
  import Confirm from "#lib/computes/Confirm.svelte";
  import * as m from "#lib/i18n/gen/pipelines-streams.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import ReasonField from "./ReasonField.svelte";
  import { detachStream, reasonProblem, type Stream } from "./streams.ts";

  let {
    ws,
    stream,
    onchanged,
    onclosed,
  }: { ws: string; stream: Stream; onchanged: () => unknown; onclosed: () => void } = $props();

  let open = $state(true);
  let reason = $state("");
  let sent = $state(false);
  $effect(() => {
    if (!open) onclosed();
  });

  const key = retryKey();
  const detach = createMutation(() => ({
    mutationFn: () => {
      const why = reason.trim();
      return detachStream(ws, stream, why, key.headers(why));
    },
    onSuccess: () => {
      key.done();
      open = false;
    },
    onSettled: () => onchanged(),
  }));
  const problem = $derived(
    (sent ? reasonProblem(reason) : undefined) ?? serverProblems(detach.error, { reason: "" })["reason"],
  );
</script>

<Confirm
  bind:open
  title={m.detachTitle({ table: stream.source_object })}
  action={m.detachAction()}
  danger
  busy={detach.isPending}
  typed={stream.source_object}
  typedLabel={m.typeName({ name: stream.source_object })}
  onconfirm={() => {
    sent = true;
    if (reasonProblem(reason) === undefined) detach.mutate();
  }}
>
  <p>{m.detachBody({ table: stream.source_object, target: stream.target_table })}</p>
  <ReasonField bind:reason error={problem} />
  {#if detach.isError && problem === undefined}<ErrorState error={detach.error} title={m.detachFailed()} />{/if}
</Confirm>
