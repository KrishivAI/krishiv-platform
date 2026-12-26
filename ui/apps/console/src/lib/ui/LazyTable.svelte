<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `DataTable.svelte`, its code loaded beside the page's own: for a list page that would weigh too much with it. The
     load starts with the page, together with the read of the rows. -->
<script lang="ts" generics="T">
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";
  import type { TableProps } from "./table.ts";

  const props: TableProps<T> = $props();

  const load = () => import("./DataTable.svelte");
</script>

<Lazy {load} loading={Loading}>
  {#snippet children(DataTable)}
    <DataTable {...props} />
  {/snippet}
</Lazy>
