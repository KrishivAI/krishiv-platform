<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- A panel of text, written in Markdown. -->
<script lang="ts">
  import { markdown } from "#lib/notebooks/markdown.ts";
  import Markdown from "#lib/notebooks/Markdown.svelte";

  let { text }: { text: string } = $props();
</script>

<div class="db-text"><Markdown blocks={markdown(text)} /></div>
