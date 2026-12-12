<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv authors -->
<!-- `/org` itself has no page: an organization administrator lands on People, anyone else on their own profile
. -->
<script lang="ts">
  import { goto } from "$app/navigation";
  import { resolve } from "$app/paths";
  import { createQuery } from "@tanstack/svelte-query";
  import { meQuery } from "#lib/session.ts";
  import ErrorState from "#lib/states/ErrorState.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const me = createQuery(meQuery);
  $effect(() => {
    if (me.data)
      void goto(me.data.organization_admin ? resolve("/(app)/org/people") : resolve("/(app)/me"), {
        replaceState: true,
      });
  });
</script>

<div class="k-page">
  {#if me.isError}<ErrorState error={me.error} onRetry={() => me.refetch()} />{:else}<Loading />{/if}
</div>
