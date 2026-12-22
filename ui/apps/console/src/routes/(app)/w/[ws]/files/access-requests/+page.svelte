<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Access requests, `/w/{ws}/files/access-requests`. The list is loaded when the page opens: named in the page itself,
     its parts would be on the frame's list of files to load first, which every page pays for. -->
<script lang="ts">
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const list = () => import("#lib/requests/RequestList.svelte");
</script>

<Lazy load={list} loading={Loading}>
  {#snippet children(RequestList)}<RequestList />{/snippet}
</Lazy>
