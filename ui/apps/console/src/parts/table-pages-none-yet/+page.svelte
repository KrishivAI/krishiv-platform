<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The first page holds no row this person may see, and there is more to read: "Show more" without a table. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";

  let count = $state(0);
  const more = () => (count += 3);
</script>

<svelte:head><title>Table: no rows on the first page</title></svelte:head>

<h1>Table: no rows on the first page</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{ rows: jobs(count), complete: false, more: count < 6 ? more : undefined }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
