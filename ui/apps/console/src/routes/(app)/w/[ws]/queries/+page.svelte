<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Activity, Queries: the queries of the last 30 days (`lib/activity/Activity.svelte`). -->
<script lang="ts">
  import { page } from "$app/state";
  import Activity from "#lib/activity/Activity.svelte";
</script>

<Activity ws={page.params.ws ?? ""} tab="queries" />
