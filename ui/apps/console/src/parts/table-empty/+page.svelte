<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- No rows and no filter: the page says what will be here and how to add it. -->
<script lang="ts">
  import Empty from "#lib/states/Empty.svelte";
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, type Job } from "../jobs.ts";
</script>

<svelte:head><title>Table: empty</title></svelte:head>

<h1>Table: empty</h1>
<DataTable label="Jobs" key={(job: Job) => job.id} columns={COLUMNS} list={{ rows: [], complete: true }}>
  {#snippet empty()}
    <Empty title="No jobs yet" body="A job runs a notebook or a query on a schedule." icon="table">
      {#snippet actions()}<button class="k-btn k-btn--primary" type="button">Create job</button>{/snippet}
    </Empty>
  {/snippet}
</DataTable>
