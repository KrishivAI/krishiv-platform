<!-- SPDX-License-Identifier: AGPL-3.0-only -->
<!-- Copyright 2026 Krishiv AI -->
<!-- The Access tab in a dialog, for an object that has no page of its own (a secret, which is a row of its list). -->
<script lang="ts">
  import { onMount } from "svelte";
  import * as m from "#lib/i18n/gen/share.ts";
  import AccessTab from "./AccessTab.svelte";

  let { ws, object, name, onclose }: { ws: string; object: string; name: string; onclose: () => void } = $props();
  const id = $props.id();

  let dialog: HTMLDialogElement | undefined = $state();
  onMount(() => dialog?.showModal());
</script>

<dialog
  bind:this={dialog}
  class="k-dialog ac-dialog"
  aria-labelledby="{id}-h"
  onclose={() => {
    if (!dialog?.open) onclose();
  }}
>
  <header><h2 id="{id}-h">{m.accessOf({ name })}</h2></header>
  <div class="body"><AccessTab {ws} {object} {name} /></div>
  <footer><button type="button" class="k-btn" onclick={() => dialog?.close()}>{m.done()}</button></footer>
</dialog>

<style>
  .ac-dialog {
    width: min(760px, 100%);
  }
</style>
