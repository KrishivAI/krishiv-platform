<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A person who may only read: no menu on the rows, and a press on a row opens it. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";
</script>

<svelte:head><title>Table: read only</title></svelte:head>

<h1>Table: read only</h1>
<DataTable label="Jobs" key={(job: Job) => job.id} columns={COLUMNS} list={{ rows: jobs(5), complete: true }}>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
