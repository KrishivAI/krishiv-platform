<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The search finds nothing; "Clear filters" brings the rows back. -->
<script lang="ts">
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, jobs, type Job } from "../jobs.ts";

  let search = $state("zzz");
  const rows = $derived(jobs(5).filter((job) => job.name.includes(search)));
  const clear = () => (search = "");
</script>

<svelte:head><title>Table: the filter finds nothing</title></svelte:head>

<h1>Table: the filter finds nothing</h1>
<DataTable
  label="Jobs"
  key={(job: Job) => job.id}
  columns={COLUMNS}
  list={{ rows, complete: true }}
  clearFilters={search ? clear : undefined}
>
  {#snippet filters()}<input class="k-input" type="search" aria-label="Search jobs" bind:value={search} />{/snippet}
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
</DataTable>
