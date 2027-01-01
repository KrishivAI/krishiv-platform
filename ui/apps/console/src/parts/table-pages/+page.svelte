<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- More rows on the server: "Show more", and no header sorts. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";

  let count = $state(3);
  const more = () => (count += 3);
</script>

<svelte:head><title>Table: read a page at a time</title></svelte:head>

<h1>Table: read a page at a time</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{ rows: jobs(count), complete: false, more: count < 9 ? more : undefined }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
