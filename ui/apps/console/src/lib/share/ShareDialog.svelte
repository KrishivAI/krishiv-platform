<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Share dialog of one object: `SharePanel` in a dialog. -->
<script lang="ts">
  import { onMount } from "svelte";
  import * as m from "#lib/i18n/gen/share.ts";
  import SharePanel from "./SharePanel.svelte";

  let { ws, object, name, onclose }: { ws: string; object: string; name: string; onclose: () => void } = $props();
  const id = $props.id();

  let dialog: HTMLDialogElement | undefined = $state();
  onMount(() => dialog?.showModal());
</script>

<dialog
  bind:this={dialog}
  class="k-dialog sh-dialog"
  aria-labelledby="{id}-h"
  onclose={() => {
    if (!dialog?.open) onclose();
  }}
>
  <header><h2 id="{id}-h">{m.title({ name })}</h2></header>
  <div class="body stack">
    <SharePanel {ws} {object} {name} />
  </div>
  <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.done()}</button></footer>
</dialog>

<style>
  .sh-dialog {
    width: min(640px, 100%);
  }
</style>
