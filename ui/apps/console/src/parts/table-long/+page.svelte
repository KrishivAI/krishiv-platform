<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The longest names, rows with nothing in most columns, and a menu on each row. -->
<script lang="ts">
  import Dropdown from "#lib/frame/Dropdown.svelte";
  import Icon from "#lib/ui/Icon.svelte";
  import DataTable from "#lib/ui/DataTable.svelte";
  import { COLUMNS, LONG, type Job } from "../jobs.ts";

  let last = $state("");
</script>

<svelte:head><title>Table: long names, missing values and a row menu</title></svelte:head>

<h1>Table: long names, missing values and a row menu</h1>
<p role="status">{last}</p>
<DataTable label="Jobs" key={(job: Job) => job.id} columns={COLUMNS} list={{ rows: LONG, complete: true }}>
  {#snippet empty()}<p>No jobs yet.</p>{/snippet}
  {#snippet acts(job)}
    <Dropdown label="More actions: {job.id}" buttonClass="k-btn k-btn--icon k-btn--ghost">
      {#snippet button()}<Icon name="more" />{/snippet}
      {#snippet items(close)}
        <button
          type="button"
          role="menuitem"
          onclick={() => {
            close();
            last = `Run ${job.id}`;
          }}
        >
          Run now
        </button>
      {/snippet}
    </Dropdown>
  {/snippet}
</DataTable>
