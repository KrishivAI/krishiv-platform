<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Table from a file, `/w/{ws}/catalog/~new-table` (U1, UI1-9 part 1; journey J15). Three steps:
     the file (upload to a volume by part URLs), the preview (`read_files(...) LIMIT 1000` on the
     person's compute) and the target (the statement shown, then sent). Skeleton of the U1 draft. -->
<script lang="ts">
  import { page } from "$app/state";
  import * as m from "#lib/i18n/gen/catalog.ts";
  import * as f from "#lib/i18n/gen/frame.ts";
  import Empty from "#lib/states/Empty.svelte";

  const ws = $derived(page.params.ws ?? "");
</script>

<svelte:head><title>{m.newTableTitle()} · {ws} · {f.productName()}</title></svelte:head>
<div class="k-page">
  <div class="k-page-head"><h1>{m.newTableTitle()}</h1></div>
  <ol>
    <li>{m.newTableStepFile()}</li>
    <li>{m.newTableStepPreview()}</li>
    <li>{m.newTableStepTarget()}</li>
  </ol>
  <Empty title={m.tabPending()} body={m.tabPendingBody()} icon="file" />
</div>
