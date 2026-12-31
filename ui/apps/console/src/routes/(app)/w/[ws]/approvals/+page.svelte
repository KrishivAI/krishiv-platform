<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The changes agents ask for are rows of Activity, Requests; an old address leads there. Each has its page still. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { page } from "$app/state";

  $effect(() => {
    const at = resolve("/(app)/w/[ws]/access", { ws: page.params.ws ?? "" });
    // eslint-disable-next-line svelte/no-navigation-without-resolve -- resolved above, with its query string
    void goto(`${at}?tab=requests`, { replace: true });
  });
</script>
