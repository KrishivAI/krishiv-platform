<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The details of the row the address names (`?open=alert:…`). Loaded with the first row that is opened. -->
<script lang="ts">
  import AlertDetails from "./AlertDetails.svelte";
  import QueryDetails from "./QueryDetails.svelte";
  import RequestDetails from "./RequestDetails.svelte";
  import type { Opened } from "./tabs.ts";

  let { ws, open, phone, list, close }: { ws: string; open: Opened; phone: boolean; list: string; close: () => void } =
    $props();
  const Part = $derived({ query: QueryDetails, alert: AlertDetails, request: RequestDetails }[open.kind]);
</script>

{#key `${ws} ${open.kind}:${open.id}`}<Part {ws} id={open.id} {phone} {list} {close} />{/key}
