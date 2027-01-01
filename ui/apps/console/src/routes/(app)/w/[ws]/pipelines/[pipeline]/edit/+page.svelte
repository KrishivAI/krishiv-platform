<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The pipeline editor, `/w/{ws}/pipelines/{id}/edit`. `?from=N` starts from the files of version N, unsaved. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { page } from "$app/state";
  import { createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { ApiError } from "#lib/api/client.ts";
  import { inWorkspace } from "#lib/frame/several.svelte.ts";
  import * as frame from "#lib/i18n/gen/frame.ts";
  import * as c from "#lib/i18n/gen/pipelines-change.ts";
  import * as m from "#lib/i18n/gen/pipelines-edit.ts";
  import * as p from "#lib/i18n/gen/pipelines.ts";
  import Editor from "#lib/pipelines/Editor.svelte";
  import type { Pipeline, PipelineVersion } from "#lib/pipelines/model.ts";
  import { idAt, pipelineQuery, versionQuery } from "#lib/pipelines/queries.ts";
  import { meQuery } from "#lib/session.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const ws = $derived(page.params.ws ?? "");
  /** Its id or its name. What was typed stays for as long as it does. */
  const at = $derived(page.params.pipeline ?? "");
  const from = $derived.by(() => {
    const n = Number(page.url.searchParams.get("from"));
    return Number.isSafeInteger(n) && n > 0 ? n : undefined;
  });

  // What the editor starts with, once: it keeps its own text after that, and a save moves the pipeline on under it.
  let start = $state.raw<{
    at: string;
    pipeline: Pipeline;
    /** None when the person may read the pipeline but not its files. */
    files: PipelineVersion["files"];
  }>();

  const me = createQuery(() => meQuery());
  const client = useQueryClient();
  // Once there is text of a pipeline, that one is read by its id: its name can become another one's.
  const pipeline = createQuery(() => pipelineQuery(ws, start?.at === at ? start.pipeline.id : at));
  const id = $derived(idAt(at, pipeline.data));
  const current = createQuery(() => ({
    ...versionQuery(ws, id ?? "", pipeline.data?.current_version ?? 0),
    enabled: pipeline.data !== undefined,
  }));
  const earlier = createQuery(() => ({
    ...versionQuery(ws, id ?? "", from ?? 0),
    enabled: !!id && from !== undefined,
  }));

  /** The name could not be looked up, and what was read at it before may be of one that has another name by now: no text
   *  is opened for that. */
  const unsure = $derived(
    start?.at !== at && pipeline.isError && pipeline.data !== undefined && pipeline.data.id !== at,
  );
  const failed = $derived(
    unsure ? pipeline : [pipeline, current, ...(from === undefined ? [] : [earlier])].find((q) => q.isError && !q.data),
  );
  const missing = $derived(failed?.error instanceof ApiError && failed.error.status === 404);
  const ready = $derived(current.data !== undefined && (from === undefined || earlier.data !== undefined));

  // Until the person may not read the pipeline, or its files, any more: the text on the page holds what was read.
  const refused = $derived(
    !pipeline.data && pipeline.error instanceof ApiError && [403, 404].includes(pipeline.error.status),
  );
  // Either version tells, also when the other could not be read.
  const withheld = $derived(
    (current.data !== undefined && !current.data.files) ||
      (from !== undefined && earlier.data !== undefined && !earlier.data.files),
  );
  function begin(of: Pipeline, files: NonNullable<typeof start>["files"]): void {
    // What is known of it by its id may be from before this read, and then its files with it.
    const { queryKey } = pipelineQuery(ws, of.id);
    const updatedAt = pipeline.dataUpdatedAt;
    if (updatedAt > (client.getQueryState(queryKey)?.dataUpdatedAt ?? 0))
      client.setQueryData(queryKey, of, { updatedAt });
    start = { at, pipeline: of, files };
  }
  $effect(() => {
    if (refused) start = undefined;
    else if (!pipeline.data) return;
    // The name may be another one's since it was read: the answer on its way says whose text this is, also when the
    // read waits for the network or for the window to be seen.
    else if (start?.at !== at && (pipeline.fetchStatus !== "idle" || unsure)) return;
    else if (withheld) {
      if (start?.at !== at || start.files) begin(pipeline.data, undefined);
    } else if (ready && current.data && (start?.at !== at || !start.files)) begin(pipeline.data, current.data.files);
  });
  /** What was read was taken away, and no answer says yet whether it may still be read: the text is kept, not shown. */
  const away = $derived(!pipeline.data);
  /** The person looks at what a check would change, not at the files. */
  let changing = $state(false);
</script>

<svelte:head>
  <title
    >{changing ? `${c.title()} · ` : ""}{pipeline.data?.name ?? m.title()} · {inWorkspace(
      ws,
    )}{frame.productName()}</title
  >
</svelte:head>
{#if start?.at === at && start.files}
  {#key at}
    <Editor
      {ws}
      pipeline={start.pipeline}
      files={start.files}
      from={from !== undefined && earlier.data?.files ? { number: from, files: earlier.data.files } : undefined}
      me={me.data?.id}
      {away}
      onchanging={(now) => (changing = now)}
    />
  {/key}
{/if}
{#if start?.at !== at || !start.files || away}
  <div class="k-page">
    {#if missing}
      <Empty title={p.notFoundTitle()} body={p.notFoundBody()} icon="pipe">
        {#snippet actions()}
          <a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines", { ws })}>{p.backToList()}</a>
        {/snippet}
      </Empty>
    {:else if failed}
      <ErrorState error={failed.error} onRetry={() => void failed.refetch()} title={m.title()} />
    {:else if start?.at === at && !away}
      <Empty title={m.noFilesTitle()} body={m.noFilesBody()} icon="pipe">
        {#snippet actions()}<a class="k-btn" href={resolve("/(app)/w/[ws]/pipelines/[pipeline]", { ws, pipeline: at })}>
            {m.backToPipeline()}
          </a>{/snippet}
      </Empty>
    {:else}
      <Loading lines={8} />
    {/if}
  </div>
{/if}
