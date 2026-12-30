<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The settings of a pipeline: its name and description, where it keeps its state, whose rights it has, and Delete. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import * as l from "#lib/i18n/gen/pipelines-list.ts";
  import * as m from "#lib/i18n/gen/pipelines.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Field from "#lib/ui/Field.svelte";
  import HelpTip from "#lib/ui/HelpTip.svelte";
  import type { Pipeline } from "./model.ts";
  import { patchPipeline, pipelineQuery, pipelinesKey } from "./queries.ts";
  import { principalText } from "./people.ts";

  let {
    ws,
    pipeline,
    me,
    editable,
    ondelete,
  }: {
    ws: string;
    pipeline: Pipeline;
    me: string | undefined;
    editable: boolean;
    ondelete: () => void;
  } = $props();

  const uid = $props.id();
  const client = useQueryClient();
  let name = $state(untrack(() => pipeline.name));
  let description = $state(untrack(() => pipeline.description ?? ""));
  const changed = $derived(name.trim() !== pipeline.name || description.trim() !== (pipeline.description ?? ""));

  const save = createMutation(() => ({
    mutationFn: (o: { name: string; description: string }) => patchPipeline(ws, pipeline, o),
    onSuccess: (now) => {
      client.setQueryData(pipelineQuery(ws, pipeline.id).queryKey, now);
      name = now.name;
      description = now.description ?? "";
    },
    onSettled: () => client.invalidateQueries({ queryKey: pipelinesKey(ws) }),
  }));
  const refusal = $derived(save.error instanceof ApiError ? save.error : undefined);
  const taken = $derived(refusal?.errorClass === "KRISHIV_PIPELINE_NAME_TAKEN" && save.variables?.name === name.trim());

  let copy = $state<"no" | "done" | "failed">("no");
  let copied: ReturnType<typeof setTimeout> | undefined;
  onDestroy(() => clearTimeout(copied));
  async function copyStorage() {
    try {
      await navigator.clipboard.writeText(pipeline.storage);
      copy = "done";
      clearTimeout(copied);
      copied = setTimeout(() => (copy = "no"), 2000);
    } catch {
      copy = "failed";
    }
  }
</script>

<div class="ps k-measure">
  <form
    aria-label={m.settingsForm()}
    onsubmit={(event) => {
      event.preventDefault();
      if (editable && changed && name.trim() && !save.isPending)
        save.mutate({ name: name.trim(), description: description.trim() });
    }}
  >
    <Field label={m.nameLabel()} id="{uid}-name" hint={m.nameHelp()} error={taken ? m.nameTaken() : undefined}>
      {#snippet control(at)}
        <input
          {...at}
          class="k-input"
          autocomplete="off"
          required
          maxlength="128"
          readonly={!editable}
          bind:value={name}
        />
      {/snippet}
    </Field>
    <Field label={m.descriptionLabel()} id="{uid}-description" hint={m.descriptionHint()}>
      {#snippet control(at)}
        <textarea {...at} class="k-textarea" rows="3" maxlength="1024" readonly={!editable} bind:value={description}
        ></textarea>
      {/snippet}
    </Field>
    {#if refusal?.status === 412}
      <p role="alert">{m.stale()}</p>
    {:else if save.isError && !taken}
      <ErrorState error={save.error} />
    {/if}
    {#if editable}
      <p class="ps-row">
        <button class="k-btn" disabled={!changed || save.isPending}>{m.save()}</button>
        <span role="status">{save.isSuccess && !changed ? m.saved() : ""}</span>
      </p>
    {/if}
  </form>

  <fieldset class="ps-mode">
    <legend>{m.modeTitle()}</legend>
    <label>
      <input type="radio" name="{uid}-mode" checked={pipeline.mode !== "continuous"} disabled />
      <span>{m.modeTriggered()}<small>{m.modeTriggeredHelp()}</small></span>
    </label>
    <label>
      <input type="radio" name="{uid}-mode" checked={pipeline.mode === "continuous"} disabled />
      <span>{m.modeContinuous()}<small>{m.modeContinuousHelp()}</small></span>
    </label>
    <p>{m.modeContinuousOff()}</p>
  </fieldset>

  <dl class="k-facts">
    <div>
      <dt>{m.storageLabel()} <HelpTip topic={m.storageLabel()} help={m.storageHelp()} /></dt>
      <dd class="ps-row">
        <code>{pipeline.storage}</code>
        <button class="k-btn k-btn--sm" onclick={() => void copyStorage()}>{m.copy()}</button>
        <span role="status">{copy === "done" ? m.copied() : copy === "failed" ? m.copyFailed() : ""}</span>
      </dd>
    </div>
    <div>
      <dt>{m.runsAsLabel()} <HelpTip topic={m.runsAsLabel()} help={m.runsAsHelp()} /></dt>
      <dd>{principalText(pipeline.run_as, me)}</dd>
    </div>
  </dl>

  {#if editable}
    <section aria-labelledby="{uid}-danger" class="ps-danger">
      <h2 id="{uid}-danger">{m.dangerTitle()}</h2>
      <p>{m.deleteTables()} {m.deleteBack()}</p>
      <button class="k-btn k-btn--danger" onclick={ondelete}>{l.remove()}</button>
    </section>
  {/if}
</div>

<style>
  .ps form {
    display: grid;
    gap: var(--space-4);
    margin-bottom: var(--space-6);
  }
  .ps-mode {
    display: grid;
    gap: var(--space-3);
    margin: 0 0 var(--space-6);
    padding: 0;
    border: 0;
  }
  .ps-mode legend {
    margin-bottom: var(--space-3);
    padding: 0;
    font: var(--t-section);
  }
  .ps-mode label {
    display: flex;
    align-items: baseline;
    gap: var(--space-3);
  }
  .ps-mode small {
    display: block;
    color: var(--muted);
  }
  .ps .k-facts {
    grid-template-columns: 1fr;
  }
  .ps-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
  }
  .ps-row code {
    overflow-wrap: anywhere;
  }
  .ps-danger {
    display: grid;
    justify-items: start;
    gap: var(--space-3);
    padding-top: var(--space-4);
    border-top: 1px solid var(--border);
  }
  .ps-danger h2 {
    font: var(--t-section);
  }
</style>
