<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- All rows are loaded, so every column with a value sorts in the browser. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";
</script>

<svelte:head><title>Table: a few rows</title></svelte:head>

<h1>Table: a few rows</h1>
<DataTable label="Jobs" key={(job: Job) => job.id} columns={COLUMNS} list={{ rows: jobs(5), complete: true }}>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
