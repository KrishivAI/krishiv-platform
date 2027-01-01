<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Nothing to show but the error; "Try again" reads once more. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";

  let failed = $state(true);
</script>

<svelte:head><title>Table: the first read failed</title></svelte:head>

<h1>Table: the first read failed</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{
    rows: failed ? undefined : jobs(3),
    complete: true,
    error: failed ? new Error("no answer") : undefined,
    retry: () => (failed = false),
  }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
