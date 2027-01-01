<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A catalog page's own read that gave nothing: "not found, or not visible to you" with the way back to the
     catalog, or, for any other failure (no connection, a server error), what went wrong and a retry. -->
<script lang="ts">
  import { resolve } from "$app/paths";
  import { ApiError } from "#lib/api/client.ts";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import Empty from "#lib/states/Empty.svelte";
  import ErrorState from "#lib/states/ErrorState.svelte";

  /** `error`: none when the read worked and found nothing. */
  let { ws, error, onRetry }: { ws: string; error?: unknown; onRetry?: () => void } = $props();

  const missing = $derived(!error || (error instanceof ApiError && (error.status === 404 || error.status === 403)));
</script>

{#if missing}
  <Empty title={m.objectNotFound()} icon="db">
    {#snippet actions()}
      <a class="k-btn" href={resolve("/(app)/w/[ws]/catalog", { ws })}>{m.backToCatalog()}</a>
    {/snippet}
  </Empty>
{:else}
  <ErrorState read {error} {onRetry} />
{/if}
