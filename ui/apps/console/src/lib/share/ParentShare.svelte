<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The warning beside a share that gives nothing, since the person cannot open the schema or catalog around it: names
     what is missing and shares it too, where the caller manages it. -->
<script lang="ts">
  import { createMutation, createQuery, useQueryClient } from "@tanstack/svelte-query";
  import { nameOf } from "#lib/access/objects.ts";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/share.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import { missingQuery, type Parent } from "./parents.ts";
  import { share } from "./write.ts";

  let {
    ws,
    object,
    who,
    parents,
    refresh,
  }: {
    ws: string;
    object: string;
    who: { id: string; name?: string | undefined };
    parents: readonly Parent[] | undefined;
    refresh: () => Promise<unknown>;
  } = $props();
  const client = useQueryClient();
  const missing = createQuery(() => missingQuery(client, ws, object, who.id, parents));
  const names = $derived((missing.data ?? []).map((p) => p.name).join(", "));
  const name = $derived(nameOf(who));
  const add = createMutation(() => ({
    mutationFn: (p: Parent) => share(ws, p.object, who.id, "use"),
    onSettled: refresh,
  }));
</script>

<div class="k-callout k-callout--warn">
  <Icon name="warn" />
  <div class="stack">
    <p>{names ? m.warnParent({ name, parent: names }) : m.warnParentUnknown({ name })}</p>
    {#each missing.data ?? [] as p (p.object)}
      <div>
        <button type="button" class="k-btn k-btn--sm" disabled={add.isPending} onclick={() => add.mutate(p)}>
          {m.shareParent({ parent: p.name, name })}
        </button>
      </div>
    {/each}
  </div>
</div>
{#if add.isError && add.variables}
  <ErrorState
    error={add.error}
    title={m.parentFailed({
      parent: add.variables.name,
      reason: add.error instanceof ApiError ? add.error.message : String(add.error),
    })}
  />
{/if}
