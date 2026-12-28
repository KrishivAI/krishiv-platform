<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- New compute, `/w/{ws}/computes/new` (wireframe compute-edit.html): `POST …/computes` with
     an Idempotency-Key (the client adds it), then the compute's page. Without CREATE COMPUTE the page says so. -->
<script lang="ts">
  /* eslint-disable svelte/no-navigation-without-resolve -- Cancel leads to the address of a page of this console, as the router gave it */
  import "#lib/computes/computes.css";
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, body } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import ComputeForm from "#lib/computes/ComputeForm.svelte";
  import { createBody, emptyForm, type FormValues } from "#lib/computes/form.ts";
  import { computeSizesQuery } from "#lib/computes/sizes.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as m from "#lib/i18n/gen/computes.ts";
  import * as fm from "#lib/i18n/gen/computes-form.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import { capabilitiesQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import { cameFrom } from "#lib/came-from.svelte.ts";
  import PageHead from "#lib/ui/PageHead.svelte";

  const ws = $derived(page.params.ws ?? "");
  const caps = createQuery(() => capabilitiesQuery(ws));
  const sizes = createQuery(() => computeSizesQuery(ws));
  const client = useQueryClient();
  const allowed = $derived(caps.data?.create.includes("compute") ?? false);

  const back = cameFrom(() => resolve("/(app)/w/[ws]/computes", { ws }));
  let values = $state<FormValues>(emptyForm());
  let seeded = false;
  $effect(() => {
    const first = sizes.data?.items.find((s) => s.available);
    if (!seeded && first) {
      seeded = true;
      values.size = first.name;
    }
  });

  const create = createMutation(() => ({
    mutationFn: async (v: FormValues) =>
      body(await api.POST("/api/v1/w/{ws}/computes", { params: { path: { ws } }, body: createBody(v) })),
    onSuccess: async (c: { name: string }) => {
      await client.invalidateQueries({ queryKey: keys.computeAll(ws) });
      await goto(resolve("/(app)/w/[ws]/computes/[compute]", { ws, compute: c.name }));
    },
  }));
</script>

<svelte:head><title>{fm.formNewTitle()} · {inWorkspace(ws)}{frame.productName()}</title></svelte:head>
<div class="k-page">
  <PageHead
    title={fm.formNewTitle()}
    back={{ href: resolve("/(app)/w/[ws]/computes", { ws }), label: m.title() }}
    help={fm.formNewSub()}
  />
  {#if caps.isSuccess && !allowed}
    <Empty title={fm.formNewTitle()} body={fm.noRightCreate()} icon="lock" />
  {:else if sizes.isPending}
    <Loading lines={5} />
  {:else if sizes.isError}
    <ErrorState read error={sizes.error} onRetry={() => sizes.refetch()} />
  {:else}
    <ComputeForm
      bind:values
      sizes={sizes.data.items}
      editing={false}
      busy={create.isPending}
      error={create.error}
      onsubmit={() => create.mutateAsync($state.snapshot(values))}
    >
      {#snippet cancel()}<a class="k-btn" href={back.path}>{fm.cancel()}</a>{/snippet}
    </ComputeForm>
  {/if}
</div>
