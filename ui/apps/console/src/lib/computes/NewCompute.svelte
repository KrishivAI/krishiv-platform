<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A new compute: its name, its size and when it stops. The server fills in the rest; the engine and the limits are on
     the page behind "Change". -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { api, ApiError, body } from "#lib/api/client.ts";
  import { frameKeys as keys } from "#lib/frame-query.ts";
  import * as fm from "#lib/i18n/gen/computes-form.ts";
  import * as m from "#lib/i18n/gen/computes-list.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { checkNew, refusedField, type NewValues } from "./form.ts";
  import IdleSelect from "./IdleSelect.svelte";
  import { IDLE_DEFAULT } from "./model.ts";
  import SizeRows from "./SizeRows.svelte";
  import { computeSizesQuery } from "./sizes.ts";

  let { ws, onclose, onmade }: { ws: string; onclose: () => void; onmade: (name: string) => void } = $props();

  const client = useQueryClient();
  const sizes = createQuery(() => computeSizesQuery(ws));
  const usable = $derived(sizes.data?.items.filter((s) => s.available) ?? []);

  let open = $state(true);
  let tried = $state(false);
  let name = $state("");
  let picked = $state("");
  let idle = $state<number | null>(IDLE_DEFAULT);
  const size = $derived(picked || (usable[0]?.name ?? ""));
  const values = $derived<NewValues>({ name: name.trim(), size, idle_timeout: idle });

  const create = createMutation(() => ({
    mutationFn: async (v: NewValues) =>
      body(await api.POST("/api/v1/w/{ws}/computes", { params: { path: { ws } }, body: { ...v, kind: "shared" } })),
    onSuccess: async (c: { name: string }) => {
      await client.invalidateQueries({ queryKey: keys.computeAll(ws) });
      onmade(c.name);
    },
  }));

  // What the server refused stands at its field until that field changes.
  const refused = $derived.by(() => {
    const e = create.error;
    if (!(e instanceof ApiError) || !create.variables) return undefined;
    const at = refusedField(e);
    if (at === "name") return create.variables.name === values.name ? at : "changed";
    if (at === "size") return create.variables.size === size ? at : "changed";
    return undefined;
  });
  const wrong = $derived(tried ? checkNew(values) : {});
  const nameError = $derived(wrong.name ?? (refused === "name" ? nameRefusal(create.error) : undefined));
  const sizeError = $derived(wrong.size ?? (refused === "size" ? (create.error as ApiError).body?.message : undefined));

  function nameRefusal(e: unknown): string | undefined {
    if (!(e instanceof ApiError)) return undefined;
    const is = (c: string) => e.errorClass === c || e.code === c;
    if (is("KRISHIV_COMPUTE_NAME_TAKEN")) return fm.nameTaken();
    if (is("KRISHIV_COMPUTE_NAME_RESERVED")) return fm.nameReserved();
    return e.body?.message;
  }

  function submit() {
    tried = true;
    if (Object.keys(checkNew(values)).length === 0) create.mutate(values);
  }
</script>

{#snippet notice()}
  {#if create.isError && !refused}<ErrorState error={create.error} title={m.createFailed()} />{/if}
{/snippet}

<FormDialog
  bind:open
  title={m.newTitle()}
  action={m.create()}
  busy={create.isPending || sizes.isPending}
  locked={create.isPending}
  onsubmit={submit}
  {onclose}
  {notice}
>
  <Field label={m.name()} help={fm.nameHelp()} {...nameError ? { error: nameError } : {}}>
    {#snippet control(at)}
      <input class="k-input" {...at} autocomplete="off" autocapitalize="none" spellcheck="false" bind:value={name} />
    {/snippet}
  </Field>
  {#if sizes.isPending}
    <Loading lines={3} />
  {:else if sizes.isError && !sizes.data}
    <ErrorState read error={sizes.error} onRetry={() => void sizes.refetch()} />
  {:else if usable.length === 0}
    <p class="k-field-msg" role="alert">{fm.noSizes()}</p>
  {:else}
    <SizeRows sizes={usable} bind:value={() => size, (v) => (picked = v)} error={sizeError} />
  {/if}
  <IdleSelect bind:value={idle} />
</FormDialog>
