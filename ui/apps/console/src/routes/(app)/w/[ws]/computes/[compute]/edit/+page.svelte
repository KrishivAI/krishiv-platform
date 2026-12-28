<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Edit a compute, `/w/{ws}/computes/{compute}/edit`: the create form for MANAGE, sending
     only what changed as a JSON merge patch with `If-Match` of the `generation` read. A `412` (every start and
     stop raises `generation`) reads the compute again: when nobody changed what this form edits, the save is sent
     again on the new generation. Otherwise the form is merged three ways: a field only someone else changed now
     shows their value; a field both changed keeps what was typed, and the page names it with their value. The
     next Save goes against the new version and sends only this person's own changes. -->
<script lang="ts">
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import ComputeForm from "#lib/computes/ComputeForm.svelte";
  import { type EditGroup, formFrom, mergeEdit, patchBody, sameEdit, type FormValues } from "#lib/computes/form.ts";
  import { minutesText, rights, type Compute } from "#lib/computes/model.ts";
  import { computeQuery } from "#lib/computes/queries.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as shared from "#lib/i18n/gen/compute.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as fm from "#lib/i18n/gen/computes-form.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.compute ?? "");
  const compute = createQuery(() => ({ ...computeQuery(ws, name), staleTime: 0 }));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const client = useQueryClient();

  // The form starts from the compute as first read and keeps what is typed when a refresh comes.
  let values = $state<FormValues | undefined>();
  let base = $state<Compute | undefined>();
  $effect(() => {
    if (compute.data && !base) {
      base = compute.data;
      values = formFrom(compute.data);
    }
  });

  // After a `412` from someone else's change: the fields both changed (with their value), and those taken.
  let conflict = $state<{ both: string[]; taken: string[] } | undefined>();

  const patch = async (v: FormValues, before: Compute) =>
    body(
      await api.PATCH("/api/v1/w/{ws}/computes/{compute}", {
        params: { path: { ws, compute: before.name }, header: ifMatch(before.generation) },
        body: patchBody(v, before),
      }),
    );

  const save = createMutation(() => ({
    mutationFn: async ({ v, before }: { v: FormValues; before: Compute }) => {
      conflict = undefined;
      try {
        return await patch(v, before);
      } catch (error) {
        if (!(error instanceof ApiError && error.status === 412)) throw error;
        const fresh = await computeQuery(ws, before.name).queryFn();
        client.setQueryData(keys.compute(ws, fresh.name), fresh);
        base = fresh;
        // A start or stop moved only `generation`: send the same change again on the new version.
        if (sameEdit(before, fresh)) return await patch(v, fresh);
        const merged = mergeEdit(v, before, fresh);
        values = merged.values;
        conflict = {
          both: merged.both.map((g) => fm.fieldIs({ field: label(g), value: valueOf(g, fresh) })),
          taken: merged.taken.map(label),
        };
        throw error;
      }
    },
    onSuccess: async (c: Compute) => {
      client.setQueryData(keys.compute(ws, c.name), c);
      await client.invalidateQueries({ queryKey: keys.computeAll(ws) });
      await goto(resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: c.name }));
    },
  }));
  function label(g: EditGroup): string {
    switch (g) {
      case "idle":
        return fm.idleStop();
      case "engine":
        return m.engineChannel();
      case "concurrency":
        return fm.concurrency();
      case "memoryGib":
        return fm.memoryPerQuery();
      default:
        return fm.timeLimit();
    }
  }
  /** The other person's value of a group, as the form would show it. */
  function valueOf(g: EditGroup, c: Compute): string {
    if (g === "idle") return c.idle_timeout == null ? shared.idleNever() : minutesText(c.idle_timeout / 60, true);
    if (g === "engine") return c.engine_setting;
    return formFrom(c)[g] || fm.engineDefault();
  }

  const missing = $derived(compute.error instanceof ApiError && compute.error.status === 404);
  const title = $derived(fm.formEditTitle({ name }));
</script>

<svelte:head><title>{title} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={missing ? m.notFoundTitle() : title}
    crumbs={[
      { label: m.title(), href: resolve("/(app)/w/[ws]/computes", { ws }) },
      { label: name, href: resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: name }) },
    ]}
  />
  {#if missing}
    <Empty title={m.notFoundTitle()} body={m.notFoundBody()} icon="cpu" />
  {:else if compute.isError}
    <ErrorState read error={compute.error} onRetry={() => compute.refetch()} />
  {:else if sizes.isError}
    <ErrorState read error={sizes.error} onRetry={() => sizes.refetch()} />
  {:else if !sizes.data || !values || !base}
    <!-- sizes.data first: a query result only notifies for the fields a render read (tracked props), so a read
         skipped by the short circuit while `values` was unset left the page on Loading when the sizes came first. -->
    <Loading lines={5} />
  {:else if !rights(base).manage}
    <Empty {title} body={fm.noRightEdit()} icon="lock" />
  {:else}
    {@const before = base}
    {#snippet changed()}
      <div class="k-callout k-callout--warn stack" role="alert">
        {#if conflict && conflict.both.length > 0}
          <p>{fm.changedBoth({ fields: conflict.both.join("; ") })}</p>
        {/if}
        {#if conflict && conflict.taken.length > 0}
          <p>{fm.changedTaken({ fields: conflict.taken.join(", ") })}</p>
        {/if}
      </div>
    {/snippet}
    <ComputeForm
      bind:values
      initial={formFrom(before)}
      sizes={sizes.data.items}
      editing={true}
      busy={save.isPending}
      error={conflict ? null : save.error}
      notice={conflict ? changed : undefined}
      onsubmit={async () => values && save.mutateAsync({ v: $state.snapshot(values), before })}
    >
      {#snippet cancel()}
        <a class="k-btn" href={resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: name })}>{fm.cancel()}</a>
      {/snippet}
    </ComputeForm>
  {/if}
</div>
