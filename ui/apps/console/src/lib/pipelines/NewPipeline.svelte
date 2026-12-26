<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "New pipeline": a name and a description. The server adds its example files, and the editor opens. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import { createPipeline, pipelineQuery, pipelinesKey } from "./queries.ts";

  let { ws, open = $bindable() }: { ws: string; open: boolean } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let name = $state("");
  let description = $state("");

  /** Counts the times the dialog opened: a creation sent before it was closed and opened again does not close it. */
  let opened = 0;
  const create = createMutation(() => ({
    mutationFn: (o: { name: string; description: string; opened: number }) => createPipeline(ws, o.name, o.description),
    onSuccess: async (made, o) => {
      client.setQueryData(pipelineQuery(ws, made.id).queryKey, made);
      void client.invalidateQueries({ queryKey: [...pipelinesKey(ws), "list"], refetchType: "none" });
      if (o.opened !== opened) return;
      open = false;
      await goto(resolve("/(app)/w/[ws]/pipelines/[pipeline]/edit", { ws, pipeline: made.id }));
    },
  }));
  // Only while the name shown is the one refused.
  const taken = $derived(
    create.error instanceof ApiError &&
      create.error.errorClass === "KRISHIV_PIPELINE_NAME_TAKEN" &&
      create.variables?.name === name.trim(),
  );

  $effect(() => {
    if (!open) return;
    opened += 1;
    name = description = "";
    // Its state changes while it runs, and would start this again.
    untrack(() => create.reset());
  });
</script>

<FormDialog
  bind:open
  title={l.newPipeline()}
  action={create.isPending ? m.creating() : m.create()}
  busy={create.isPending}
  onsubmit={() => {
    if (name.trim() && !create.isPending) create.mutate({ name: name.trim(), description: description.trim(), opened });
  }}
>
  <Field label={m.nameLabel()} id="{uid}-name" hint={m.nameHelp()} error={taken ? m.nameTaken() : undefined}>
    {#snippet control(at)}
      <input {...at} class="k-input" autocomplete="off" required maxlength="128" bind:value={name} />
    {/snippet}
  </Field>
  <Field label={m.descriptionLabel()} id="{uid}-description" hint={m.descriptionHint()}>
    {#snippet control(at)}
      <textarea {...at} class="k-textarea" rows="3" maxlength="1024" bind:value={description}></textarea>
    {/snippet}
  </Field>
  {#if create.isError && !taken}<ErrorState error={create.error} />{/if}
</FormDialog>
