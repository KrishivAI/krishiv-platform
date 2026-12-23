<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A statement that did not run because its compute is stopped and waits for a person's Start (`stopped_by_user`,
     `crash_loop`): why it stopped, and Start, which then runs the statement again. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, type ErrorObject } from "#lib/api/client.ts";
  import { refusalText, type Compute } from "#lib/computes/model.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import { keys } from "#lib/query.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";

  let {
    ws,
    compute,
    failure,
    onStarted,
  }: { ws: string; compute: Compute; failure: ErrorObject; onStarted: () => void } = $props();

  const client = useQueryClient();
  const start = createMutation(() => ({
    mutationFn: async () => {
      await api.POST("/api/v1/w/{ws}/computes/{compute}:start", { params: { path: { ws, compute: compute.name } } });
    },
    onSuccess: () => onStarted(),
    onSettled: () => client.invalidateQueries({ queryKey: keys.computeAll(ws) }),
  }));
  const reason = $derived(compute.start_refusal ? refusalText(compute.start_refusal) : failure.message);
  const startError = $derived(start.error instanceof Error ? start.error.message : "");
</script>

<ErrorState
  error={new ApiError(409, { ...failure, message: reason })}
  title={m.stoppedRunTitle({ name: compute.name })}
  retryLabel={m.startAndRun({ name: compute.name })}
  onRetry={() => {
    if (!start.isPending) start.mutate();
  }}
/>
{#if start.isError}
  <ErrorState error={start.error} title={m.startFailed({ name: compute.name, reason: startError })} />
{/if}
