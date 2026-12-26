<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The rows that are here stay; the error stands under them. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";

  let failed = $state(true);
  const more = () => {};
</script>

<svelte:head><title>Table: a later page failed</title></svelte:head>

<h1>Table: a later page failed</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{
    rows: jobs(failed ? 3 : 6),
    complete: false,
    more: failed ? more : undefined,
    error: failed ? new Error("no answer") : undefined,
    retry: () => (failed = false),
  }}
>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
