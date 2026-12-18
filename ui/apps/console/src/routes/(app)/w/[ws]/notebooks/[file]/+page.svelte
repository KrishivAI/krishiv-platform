<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- Notebook, `/w/{ws}/notebooks/{file}`: the page of one file (`NotebookPage.svelte`), made anew for another one, so
     no save, run or kernel of the notebook left reaches the next. -->
<script lang="ts">
  import { page } from "$app/state";
  import NotebookPage from "#lib/notebooks/NotebookPage.svelte";

  const ws = $derived(page.params.ws ?? "");
  const file = $derived(page.params.file ?? "");
</script>

{#key `${ws}/${file}`}<NotebookPage {ws} {file} />{/key}
