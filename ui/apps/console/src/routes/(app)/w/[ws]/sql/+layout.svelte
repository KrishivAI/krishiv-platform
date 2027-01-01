<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The SQL page starts afresh when another person signs in while it is open (in another tab of the browser): its text,
     values and results are the last one's. -->
<script lang="ts">
  import { onDestroy } from "svelte";
  import { onOtherPerson } from "#lib/person.ts";

  let { children } = $props();
  let person = $state(0);
  onDestroy(onOtherPerson(() => person++));
</script>

{#key person}{@render children()}{/key}
