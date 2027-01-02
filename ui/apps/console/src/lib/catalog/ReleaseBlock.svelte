<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Releases a view from the block of one policy, with the reason that the audit log keeps. -->
<script lang="ts">
  import { createMutation, useQueryClient } from "@tanstack/svelte-query";
  import * as m from "#lib/i18n/gen/datasetupdates.ts";
  import Field from "#lib/ui/Field.svelte";
  import FormDialog from "#lib/ui/FormDialog.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { type DatasetBlock, reasonProblem, releaseBlock, releaseRefusal } from "./datasets.ts";
  import { datasetKey } from "./queries.ts";

  let {
    ws,
    name,
    dataset,
    block,
    onclose,
  }: { ws: string; name: string; dataset: string; block: DatasetBlock; onclose: () => void } = $props();

  const client = useQueryClient();
  let reason = $state("");
  let wrong = $state<string>();
  const release = createMutation(() => ({
    mutationFn: (why: string) => releaseBlock(ws, dataset, block, why),
    onSuccess: () => onclose(),
    // Also after a refusal: someone else may have released it first.
    onSettled: () => client.invalidateQueries({ queryKey: datasetKey(ws, name) }),
  }));

  function submit() {
    wrong = reasonProblem(reason);
    if (!wrong) release.mutate(reason.trim());
  }
</script>

<FormDialog
  open
  title={m.releaseTitle()}
  action={m.release()}
  busy={release.isPending}
  onsubmit={submit}
  {onclose}
  notice={release.isError ? refused : undefined}
>
  <p>{m.releaseBody({ view: name, source: block.source_name ?? "" })}</p>
  <Field label={m.reasonLabel()} help={m.reasonHelp()} error={wrong}>
    {#snippet control(on)}
      <textarea class="k-textarea" rows="3" {...on} bind:value={reason} readonly={release.isPending}></textarea>
    {/snippet}
  </Field>
</FormDialog>

{#snippet refused()}
  <div class="k-callout k-callout--warn" role="alert">
    <Icon name="warn" />
    <p>{releaseRefusal(release.error)}</p>
  </div>
{/snippet}
