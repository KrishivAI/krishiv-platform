<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The page reads the sort from the address and asks for that order. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { jobs, SERVER_COLUMNS, type Job } from "../jobs.ts";
  import { shownUrl } from "#lib/shown-url.ts";
  import { parseSort, sortRows } from "#lib/ui/table.ts";

  const loaded = { complete: false, server: true };
  const sort = $derived(parseSort(shownUrl().searchParams, SERVER_COLUMNS, loaded) ?? { id: "name", desc: false });
  // Stands for the server, which sorts all 9 and answers with the first 4.
  const rows = $derived(
    sortRows(
      jobs(9),
      SERVER_COLUMNS.find((c) => c.id === sort.id),
      sort.desc,
      "en",
    ).slice(0, 4),
  );
  const more = () => {};
</script>

<svelte:head><title>Table: sorted by the server</title></svelte:head>

<h1>Table: sorted by the server</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={SERVER_COLUMNS}
  first={{ id: "name", desc: false }}
  list={{ rows, complete: false, more }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
