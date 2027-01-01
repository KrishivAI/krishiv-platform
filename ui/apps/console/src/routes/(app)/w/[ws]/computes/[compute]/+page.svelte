<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- One compute, `/w/{ws}/computes/{compute}` (`lib/computes/ComputePage.svelte`): nothing of one is kept for the next. -->
<script lang="ts">
  import { page } from "$app/state";
  import Lazy from "#lib/states/Lazy.svelte";
  import Loading from "#lib/states/Loading.svelte";

  const computePage = () => import("#lib/computes/ComputePage.svelte");

  const ws = $derived(page.params.ws ?? "");
  const name = $derived(page.params.compute ?? "");
</script>

{#key `${ws}/${name}`}
  <Lazy load={computePage} loading={Loading}>
    {#snippet children(ComputePage)}<ComputePage {ws} {name} />{/snippet}
  </Lazy>
{/key}
