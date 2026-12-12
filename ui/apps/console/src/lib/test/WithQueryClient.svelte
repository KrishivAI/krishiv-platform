<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- View tests: renders a page inside the query cache the root layout provides (TA5.5), with no retries. -->
<script lang="ts">
  import { QueryClient, QueryClientProvider } from "@tanstack/svelte-query";
  import type { Component } from "svelte";

  let { page }: { page: Component } = $props();
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const Page = $derived(page);
</script>

<QueryClientProvider {client}>
  <Page />
</QueryClientProvider>
