<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The size of a compute and when it stops. Two requests: the idle stop first, because it interrupts nothing; a new
     size starts the compute again. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import * as m from "#lib/i18n/gen/computes-list.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { refusedField } from "./form.ts";
  import IdleSelect from "./IdleSelect.svelte";
  import type { Compute } from "./model.ts";
  import { computeQuery } from "./queries.ts";
  import { idleText } from "./rows.ts";
  import SizeRows from "./SizeRows.svelte";
  import { computeSizesQuery } from "./sizes.ts";

  let { ws, compute, onclose }: { ws: string; compute: Compute; onclose: () => void } = $props();

  const client = useQueryClient();
  const sizes = createQuery(() => computeSizesQuery(ws));

  // The compute as this window last read it: the list goes on being read behind it.
  // svelte-ignore state_referenced_locally
  let base = $state.raw(compute);
  // svelte-ignore state_referenced_locally
  let size = $state(compute.size);
  // svelte-ignore state_referenced_locally
  let idle = $state<number | null>(compute.idle_timeout);
  let open = $state(true);
  let theirs = $state<string>();
  const usable = $derived(sizes.data?.items.filter((s) => s.available || s.name === base.size) ?? []);
  const live = $derived(base.state !== "stopped" && base.state !== "failed");

  const patch = async (of: Compute) =>
    body(
      await api.PATCH("/api/v1/w/{ws}/computes/{compute}", {
        params: { path: { ws, compute: of.name }, header: ifMatch(of.generation) },
        body: { idle_timeout: idle },
      }),
    );

  /** False when the person has to look at the idle stop again. */
  async function saveIdle(): Promise<boolean> {
    if (idle === base.idle_timeout) return true;
    const before = base;
    try {
      base = await patch(before);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 412)) throw e;
      const fresh = await computeQuery(ws, before.name).queryFn();
      base = fresh;
      if (fresh.idle_timeout === idle) return true;
      if (fresh.idle_timeout !== before.idle_timeout) {
        theirs = m.changedBoth({ value: idleText(fresh.idle_timeout) });
        return false;
      }
      // A start or stop moved only the version.
      base = await patch(fresh);
    }
    return true;
  }

  let step = $state<"idle" | "size">("idle");
  const save = createMutation(() => ({
    mutationFn: async () => {
      theirs = undefined;
      step = "idle";
      if (!(await saveIdle())) return false;
      if (size === base.size) return true;
      step = "size";
      await api.POST("/api/v1/w/{ws}/computes/{compute}:resize", {
        params: { path: { ws, compute: base.name } },
        body: { size },
      });
      return true;
    },
    onSuccess: (done: boolean) => {
      if (done) onclose();
    },
    onSettled: () => client.invalidateQueries({ queryKey: keys.computeAll(ws) }),
  }));
  const refusal = $derived(save.error instanceof ApiError ? save.error : undefined);
  const sizeError = $derived(
    step === "size" && refusal && refusedField(refusal) === "size" ? refusal.body?.message : undefined,
  );
</script>

{#snippet notice()}
  {#if save.isError && !sizeError}
    <ErrorState error={save.error} title={step === "size" ? m.sizeFailed() : m.changeFailed()} />
  {/if}
{/snippet}

<FormDialog
  bind:open
  title={m.changeTitle({ name: compute.name })}
  action={m.save()}
  busy={save.isPending || sizes.isPending}
  locked={save.isPending}
  onsubmit={() => save.mutate()}
  {onclose}
  {notice}
>
  {#if sizes.isPending}
    <Loading lines={3} />
  {:else if sizes.isError && !sizes.data}
    <ErrorState read error={sizes.error} onRetry={() => void sizes.refetch()} />
  {:else}
    <SizeRows sizes={usable} bind:value={size} error={sizeError} />
    {#if live && size !== base.size}<p class="muted" role="status">{m.restarts()}</p>{/if}
  {/if}
  <IdleSelect bind:value={idle} other={base.idle_timeout} error={theirs} />
  <p><a href={resolve("/(app)/w/[ws]/computes/[compute]/edit", { ws, compute: compute.name })}>{m.more()}</a></p>
</FormDialog>
