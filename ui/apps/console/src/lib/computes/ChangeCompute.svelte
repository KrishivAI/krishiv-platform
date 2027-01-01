<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The size of a compute and when it stops. Two requests: the idle stop first, because it interrupts nothing; a new
     size starts the compute again. -->
<script lang="ts">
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

  let {
    ws,
    compute,
    onclose,
    onengine,
  }: {
    ws: string;
    compute: Compute;
    onclose: () => void;
    /** The person wants the engine and the limits instead: this window goes, unsaved. */
    onengine: () => void;
  } = $props();

  const client = useQueryClient();
  const sizes = createQuery(() => computeSizesQuery(ws));

  // The window is for this one compute, not for its name: a deleted compute's name can be taken again.
  // svelte-ignore state_referenced_locally
  const id = compute.id;
  let replaced = $state<"before" | "changed">();
  // The compute as this window last read it: the list goes on being read behind it.
  // svelte-ignore state_referenced_locally
  let base = $state.raw(compute);
  // svelte-ignore state_referenced_locally
  let size = $state(compute.size);
  // svelte-ignore state_referenced_locally
  let idle = $state<number | null>(compute.idle_timeout);
  let open = $state(true);
  /** What each of the two was when the person last saw it: only what differs from that is theirs to send. */
  // svelte-ignore state_referenced_locally
  let seen = $state.raw({ size: compute.size, idle: compute.idle_timeout });
  /** What somebody else made of a value that the person changed too. */
  let theirs = $state.raw<{ size?: string; idle?: string }>({});
  const usable = $derived(sizes.data?.items.filter((s) => s.available || s.name === base.size) ?? []);
  const live = $derived(base.state !== "stopped" && base.state !== "failed");

  const patch = async (of: Compute) =>
    body(
      await api.PATCH("/api/v1/w/{ws}/computes/{compute}", {
        params: { path: { ws, compute: of.name }, header: ifMatch(of.generation) },
        body: { idle_timeout: idle },
      }),
    );

  /** Goes on from the compute as it is now: what the person left alone follows it. False when somebody else changed what
   *  the person changed too, who then has to look at it again. */
  function goOnFrom(fresh: Compute, sent = false): boolean {
    if (fresh.id !== id) {
      replaced = sent ? "changed" : "before";
      return false;
    }
    const both: typeof theirs = {};
    if (size === seen.size) size = fresh.size;
    else if (fresh.size !== seen.size && fresh.size !== size) both.size = m.changedBoth({ value: fresh.size });
    if (idle === seen.idle) idle = fresh.idle_timeout;
    else if (fresh.idle_timeout !== seen.idle && fresh.idle_timeout !== idle)
      both.idle = m.changedBoth({ value: idleText(fresh.idle_timeout) });
    base = fresh;
    seen = { size: fresh.size, idle: fresh.idle_timeout };
    theirs = both;
    return both.size === undefined && both.idle === undefined;
  }
  const readAgain = async () => goOnFrom(await computeQuery(ws, base.name).queryFn());

  /** False when the person has to look again. */
  async function saveIdle(): Promise<boolean> {
    try {
      return goOnFrom(await patch(base), true);
    } catch (e) {
      if (!(e instanceof ApiError && e.status === 412)) throw e;
      if (!(await readAgain())) return false;
      // A start, a stop or another size moved only the version.
      return idle === seen.idle || goOnFrom(await patch(base), true);
    }
  }

  let step = $state<"idle" | "size">("idle");
  const save = createMutation(() => ({
    mutationFn: async () => {
      theirs = {};
      replaced = undefined;
      step = "idle";
      // Read first: a resize names no version, and the version alone does not tell another compute of this name apart.
      if (!(await readAgain())) return false;
      if (idle !== seen.idle && !(await saveIdle())) return false;
      if (size === seen.size) return true;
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
  {#if replaced}
    <p role="alert">{replaced === "changed" ? m.replacedChanged({ name: compute.name }) : m.replaced()}</p>
  {:else if save.isError && !sizeError}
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
    <SizeRows sizes={usable} bind:value={size} error={sizeError ?? theirs.size} disabled={save.isPending} />
    {#if live && size !== base.size}<p class="muted" role="status">{m.restarts()}</p>{/if}
  {/if}
  <IdleSelect bind:value={idle} other={base.idle_timeout} error={theirs.idle} disabled={save.isPending} />
  <p>
    <button type="button" class="k-btn k-btn--ghost k-btn--sm" disabled={save.isPending} onclick={onengine}>
      {m.more()}
    </button>
  </p>
</FormDialog>
