<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- `/org` itself has no page yet: it opens People, the menu's first entry. Only an organization administrator gets
     here (the layout). -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import Loading from "#lib/states/Loading.svelte";

  $effect(() => void goto(resolve("/(app)/org/people"), { replaceState: true }));
</script>

<div class="k-page"><Loading /></div>
