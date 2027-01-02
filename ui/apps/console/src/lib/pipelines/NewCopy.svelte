<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The window that makes a person's own copy of a pipeline: which tables it builds, and how many rows it reads. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { onDestroy, untrack } from "svelte";
  import { ApiError } from "#lib/api/client.ts";
  import { retryKey } from "#lib/api/retry-key.ts";
  import * as m from "#lib/i18n/gen/pipelines-copy.ts";
  import { locale } from "#lib/i18n/runtime.svelte.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import Radios from "#lib/ui/Radios.svelte";
  import { type Build, copyBody, copyPipeline, isTable, percentText } from "./copies.ts";
  import { type Pipeline, problemsOf } from "./model.ts";
  import { graphQuery, pipelinesKey } from "./queries.ts";

  let { ws, pipeline, open = $bindable() }: { ws: string; pipeline: Pipeline; open: boolean } = $props();

  const id = $props.id();
  const client = useQueryClient();
  let build = $state<Build>("changed");
  let chosen = $state<string[]>([]);
  let percent = $state("");
  let tried = $state(false);

  const graph = createQuery(() => ({ ...graphQuery(ws, pipeline.id), enabled: open && build === "chosen" }));
  const tables = $derived(graph.data?.datasets.filter(isTable).map((d) => d.name) ?? []);
  // A table that is gone from the pipeline meanwhile cannot be unticked any more.
  const picked = $derived(chosen.filter((name) => tables.includes(name)));
  const none = $derived(build === "chosen" && picked.length === 0);

  let gone = false;
  onDestroy(() => (gone = true));
  const key = retryKey();
  type Sent = { ws: string; id: string; body: ReturnType<typeof copyBody> };
  const make = createMutation(() => ({
    mutationFn: (sent: Sent) => copyPipeline(sent.ws, sent.id, sent.body, key.headers(sent)),
    onSuccess: async (made: { copy: string; building: string | undefined }, sent: Sent) => {
      key.done();
      void client.invalidateQueries({ queryKey: pipelinesKey(sent.ws) });
      // Its page was left before the answer came: the person is somewhere else by now.
      if (gone) return;
      open = false;
      const to = resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws: sent.ws, pipeline: made.copy });
      // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above
      await goto(made.building ? `${to}?making=${encodeURIComponent(made.building)}` : to);
    },
  }));
  const refused = $derived(make.error instanceof ApiError ? make.error.body : undefined);
  const problems = $derived(problemsOf(refused?.details));

  $effect(() => {
    // Its state changes while it runs, and would start this again.
    if (open)
      untrack(() => {
        make.reset();
        tried = false;
      });
  });
</script>

{#snippet notice()}
  {#if make.isError}
    <ErrorState
      error={make.error}
      title={refused?.class === "KRISHIV_PIPELINE_NOT_COPYABLE" ? m.cannot({ name: pipeline.name }) : m.makeFailed()}
    />
    {#if problems.length > 0}
      <ul>
        {#each problems as problem, i (i)}<li>{problem.message}</li>{/each}
      </ul>
    {/if}
  {/if}
{/snippet}

<FormDialog
  bind:open
  title={m.start()}
  action={m.make()}
  look="window"
  busy={make.isPending}
  locked={make.isPending}
  notice={make.isError ? notice : undefined}
  onsubmit={() => {
    tried = true;
    if (none) return;
    make.mutate({
      ws,
      id: pipeline.id,
      body: copyBody(build, picked, percent === "" ? undefined : Number(percent)),
    });
  }}
>
  <p>{m.newLead()}</p>
  <Radios
    label={m.toBuild()}
    bind:value={build}
    options={[
      { value: "changed", label: m.buildChanged(), line: m.buildChangedNote() },
      { value: "chosen", label: m.buildChosen() },
      { value: "all", label: m.buildAll() },
    ]}
  />
  {#if build === "chosen"}
    {#if graph.isPending}
      <Loading lines={2} />
    {:else if graph.isError && !graph.data}
      <ErrorState read error={graph.error} onRetry={() => void graph.refetch()} />
    {:else if tables.length === 0}
      <p>{m.tablesNone()}</p>
    {:else}
      <div class="k-field" class:k-field--error={tried && none} role="group" aria-labelledby="{id}-tables">
        <span class="k-label" id="{id}-tables">{m.tables()}</span>
        {#each tables as name, i (name)}
          <label class="k-check">
            <input
              type="checkbox"
              value={name}
              bind:group={chosen}
              aria-invalid={tried && none && i === 0 ? "true" : undefined}
              aria-describedby={tried && none ? `${id}-none` : undefined}
            />{name}
          </label>
        {/each}
        {#if tried && none}<p class="k-field-msg" id="{id}-none">{m.noTables()}</p>{/if}
      </div>
    {/if}
  {/if}
  <div class="k-field">
    <label for="{id}-rows">{m.rows()}</label>
    <span class="k-select-wrap">
      <select class="k-select" id="{id}-rows" bind:value={percent}>
        <option value="">{m.rowsAll()}</option>
        {#each [1, 10] as part (part)}
          <option value={String(part)}>{m.rowsPart({ percent: percentText(part, locale()) })}</option>
        {/each}
      </select>
      <Icon name="cd" small />
    </span>
  </div>
</FormDialog>
