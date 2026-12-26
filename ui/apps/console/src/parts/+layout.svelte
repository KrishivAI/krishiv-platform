<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The console's styles and a query client that calls no server by itself; none of the console's frame. -->
<script lang="ts">
  import "#lib/ui/tokens.css";
  import "#lib/ui/ui.css";
  import "../app.css";
  import { QueryClient, QueryClientProvider } from "@tanstack/svelte-query";

  let { children } = $props();

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
</script>

<QueryClientProvider {client}>
  <main>{@render children()}</main>
</QueryClientProvider>
