<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- "Columns" shows and hides them; the browser keeps the choice. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";
</script>

<svelte:head><title>Table: chosen columns</title></svelte:head>

<h1>Table: chosen columns</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  id="example-jobs"
  list={{ rows: jobs(5), complete: true }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
