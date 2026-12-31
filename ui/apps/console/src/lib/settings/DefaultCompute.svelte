<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The compute that is used where a person has not chosen one. Loaded when first opened. Someone else's change
     meanwhile is named beside the field and what was chosen stays. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { api, ApiError, body, ifMatch } from "#lib/api/client.ts";
  import { computesQuery, defaultComputeQuery } from "#lib/computes/queries.ts";
  import * as o from "#lib/i18n/gen/settings-overview.ts";
  import * as m from "#lib/i18n/gen/settings.ts";
  import { parse, SETTING_KEYS, settingsQuery, textOf } from "#lib/settings/model.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";

  let { open = $bindable(false), ws }: { open?: boolean; ws: string } = $props();

  const id = $props.id();
  const client = useQueryClient();
  const settings = createQuery(() => settingsQuery(ws));
  const computes = createQuery(() => computesQuery(ws));
  const stored = $derived(textOf("compute", settings.data?.compute.value));
  let chosen = $state("");
  let version = 0;
  let error = $state("");
  $effect(() => {
    if (!open) return;
    untrack(() => {
      chosen = stored;
      version = settings.data?.compute.version ?? 0;
      error = "";
    });
  });

  const items = $derived(computes.data?.items ?? []);
  const nameOf = (compute: string) =>
    compute === ""
      ? m.computeNone()
      : (items.find((c) => c.id === compute)?.name ?? (computes.data ? m.computeGone({ compute }) : compute));
  // The one that is set stays a choice when it is not in the list, or when the list did not load.
  const other = $derived(stored !== "" && !items.some((c) => c.id === stored) ? stored : undefined);

  const save = createMutation(() => ({
    mutationFn: async (compute: string) => {
      const parsed = parse("compute", compute);
      return body(
        await api.PUT("/api/v1/w/{ws}/settings/{key}", {
          params: { path: { ws, key: SETTING_KEYS.compute }, header: ifMatch(version) },
          body: { value: parsed.ok ? parsed.value : null },
        }),
      );
    },
    onSuccess: async (set) => {
      client.setQueryData(settingsQuery(ws).queryKey, (old: typeof settings.data) => old && { ...old, compute: set });
      open = false;
      // The compute pickers start from it.
      await client.invalidateQueries({ queryKey: defaultComputeQuery(ws).queryKey });
    },
    onError: async (e: unknown) => {
      if (e instanceof ApiError && e.status === 412) {
        const fresh = await settings.refetch();
        if (fresh.data) {
          version = fresh.data.compute.version;
          error = m.stale({ value: nameOf(textOf("compute", fresh.data.compute.value)) });
          return;
        }
      }
      error =
        e instanceof ApiError && e.status === 400
          ? e.message
          : m.failed({ reason: e instanceof Error ? e.message : String(e) });
    },
  }));
  function confirm() {
    error = "";
    if (chosen === stored) open = false;
    else save.mutate(chosen);
  }
</script>

<FormDialog bind:open title={o.compute()} action={o.save()} busy={save.isPending} onsubmit={confirm}>
  <Field label={o.compute()} {id} hint={o.computeHelp()} {error}>
    {#snippet control(at)}
      <span class="k-select-wrap">
        <select class="k-select" {...at} bind:value={chosen}>
          <option value="">{m.computeNone()}</option>
          {#if other}<option value={other}>{nameOf(other)}</option>{/if}
          {#each items as c (c.id)}<option value={c.id}>{c.name}</option>{/each}
        </select>
        <Icon name="cd" small />
      </span>
    {/snippet}
  </Field>
  {#if computes.isError && !computes.data}
    <ErrorState error={computes.error} title={m.computesFailed()} onRetry={() => computes.refetch()} />
  {/if}
</FormDialog>
