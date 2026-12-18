<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A page as many are: it looks at the state of its second read only when the first one has answered. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import { makeQueryClient } from "#lib/frame-query.ts";

  let { first, second }: { first: () => Promise<string>; second: () => Promise<string> } = $props();
  const client = makeQueryClient();
  const a = createQuery(
    () => ({ queryKey: ["first"], queryFn: first, retry: false }),
    () => client,
  );
  const b = createQuery(
    () => ({ queryKey: ["second"], queryFn: second, retry: false }),
    () => client,
  );
  const title = $derived(a.data ?? b.data ?? "No title yet");
</script>

<h1>{title}</h1>
{#if a.isPending}<p>Waiting</p>
{:else if b.isPending}<p>Loading</p>
{:else if b.isError}<p>Failed</p>{/if}
