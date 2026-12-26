<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The first read has not ended. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, type Job } from "../jobs.ts";
</script>

<svelte:head><title>Table: loading</title></svelte:head>

<h1>Table: loading</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{ rows: undefined, complete: false, loading: true }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
