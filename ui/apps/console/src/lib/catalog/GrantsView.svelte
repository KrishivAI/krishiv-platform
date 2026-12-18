<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Grants tab of a catalog page (U1.2): who holds which verb on this object and
     where each row comes from, the access page's GrantsTab with the object fixed. Grant and revoke show only to a
     person who holds MANAGE on it (asked once with `access:explain` about the caller); a viewer sees the rows only.
     Its own chunk: the catalog page loads it when the tab opens. -->
<script lang="ts">
  import { createQuery } from "@tanstack/svelte-query";
  import "#lib/access/access.css";
  import GrantsTab from "#lib/access/GrantsTab.svelte";
  import { managesQuery } from "#lib/access/model.ts";
  import Loading from "#lib/states/Loading.svelte";

  let { ws, object }: { ws: string; object: string } = $props();
  const manages = createQuery(() => ({ ...managesQuery(ws, object), retry: false }));
</script>

{#if manages.isPending}
  <Loading lines={3} />
{:else}
  <GrantsTab {ws} {object} fixed manage={manages.data === true} />
{/if}
